//! Bound setup polling frames independently from concurrent stream operations.
use crate::{sd, streams, Phase, TIME};
use core::sync::atomic::Ordering::Relaxed;
use embassy_stm32::{
    sdmmc::{
        sd::{CmdBlock, StorageDevice},
        Sdmmc,
    },
    time::Hertz,
};
use exfat_slim::asynchronous::{file::OpenOptions, file_system::FileSystem};
use raylar_drivers::storage::{detect_exfat_volume, PartitionedBlockDevice, StorageDriver};
use raylar_storage_service::{StorageLayout, StreamHandle, StreamKind};
pub struct Setup {
    pub old_log_length: u64,
    pub serial: u32,
    pub log_stream: StreamHandle,
    pub schedule: Option<raylar_scheduler_service::ScheduleView<'static>>,
}
type Fs = FileSystem<PartitionedBlockDevice<sd::L4Sd<'static, 'static>>, 512, 1>;
#[cfg(all(feature = "sd-clock-12mhz", feature = "sd-clock-4mhz"))]
compile_error!("Select only one L4 SD clock test: sd-clock-12mhz or sd-clock-4mhz");
// The L4's 48 MHz SDMMC kernel divides exactly to each selected bus rate.
// Also use this rate as the data timeout count to preserve one second.
pub const SD_CLOCK_HZ: u32 = if cfg!(feature = "sd-clock-4mhz") {
    4_000_000
} else if cfg!(feature = "sd-clock-12mhz") {
    12_000_000
} else {
    24_000_000
};
pub async fn storage(
    sdmmc: &'static mut Sdmmc<'static>,
    mut journal: raylar_config_service::persistence::Journal<
        raylar_config_service::l4::L4Flash<'static>,
    >,
    configuration_bytes: &mut [u8],
) -> Setup {
    #[cfg(feature = "sd-clock-4mhz")]
    defmt::info!(
        "L4 SD controlled_test=clock_4mhz bus_hz={} data_timeout_cycles={} data_timeout_ms=1000",
        SD_CLOCK_HZ,
        SD_CLOCK_HZ
    );
    #[cfg(feature = "sd-clock-12mhz")]
    defmt::info!(
        "L4 SD controlled_test=clock_12mhz bus_hz={} data_timeout_cycles={} data_timeout_ms=1000",
        SD_CLOCK_HZ,
        SD_CLOCK_HZ
    );
    let mut command = CmdBlock::new();
    let card = sd::observe(
        "card.initialize",
        true,
        StorageDevice::new_sd_card(sdmmc, &mut command, Hertz(SD_CLOCK_HZ)),
    )
    .await
    .unwrap();
    let serial = card.card().cid.serial();
    let mut raw = sd::L4Sd::new(card);
    let volume = sd::observe("volume.detect", true, detect_exfat_volume(&mut raw))
        .await
        .unwrap();
    let mut fs: FileSystem<_, 512, 1> = FileSystem::new(PartitionedBlockDevice::new(raw, volume));
    Phase(sd::observe("configuration.mount", true, fs.mount()))
        .await
        .unwrap();
    crate::stack_probe::check("configuration_mount");
    // Drop the SD reader's polling frame before synchronous JSON/RPC processing.
    // Combining them nests filesystem scratch beneath the configuration parser
    // and overflows the L4's SRAM2 stack, even while no SD I/O is in flight.
    let input = Phase(read_configuration(&mut fs, configuration_bytes)).await;
    crate::stack_probe::check("configuration_read");
    let selected = super::configuration::apply(input, &mut journal);
    let schedule = super::configuration::finalize(journal, selected);
    crate::stack_probe::check("configuration_loaded");
    let (_, free, cluster) = Phase(sd::observe("filesystem.space_info", true, fs.space_info()))
        .await
        .unwrap();
    defmt::assert!(
        aardwolf::policy::can_start_audio_bytes(
            free,
            cluster,
            0,
            super::configuration::audio_file_bytes()
        ),
        "AARDWOLF L4 insufficient free space"
    );
    let (mut old_log_length, needs_separator) = Phase(inspect_syslog(&mut fs)).await;
    if cfg!(feature = "inspect-syslog") {
        core::future::pending::<()>().await;
    }
    defmt::assert!(old_log_length < aardwolf::config::LOG_BUDGET_BYTES);
    defmt::info!(
        "AARDWOLF L4 SD ready serial={:08x} free_bytes={} cluster_bytes={} old_syslog_bytes={}",
        serial,
        free,
        cluster,
        old_log_length
    );
    install_service(fs.unmount());
    Phase(mount_global()).await;
    crate::stack_probe::check("storage_installed");
    sd::WRITE_ALLOWED.store(true, Relaxed);
    let log_stream = Phase(open_log()).await;
    // A reset can leave a checkpoint at a sector boundary within a log line.
    // Append a separator; never rewrite or remove the existing suffix.
    if needs_separator {
        let mut guard = streams::STORAGE.lock().await;
        let service = guard.as_mut().unwrap();
        Phase(sd::observe(
            "syslog.separator.write",
            true,
            service.write(log_stream, b"\n"),
        ))
        .await
        .unwrap();
        Phase(sd::observe(
            "syslog.separator.flush",
            true,
            service.flush(log_stream),
        ))
        .await
        .unwrap();
        old_log_length += 1;
        defmt::info!("AARDWOLF L4 syslog appended separator after interrupted line");
    }
    Setup {
        old_log_length,
        serial,
        log_stream,
        schedule,
    }
}

async fn read_configuration<'a>(
    fs: &mut Fs,
    bytes: &'a mut [u8],
) -> raylar_config_service::SdInput<'a> {
    use raylar_config_service::{Error, SdInput, CONFIG_PATH, MAX_CONFIG_BYTES};
    assert!(bytes.len() >= MAX_CONFIG_BYTES);
    let path = CONFIG_PATH;
    match Phase(fs.exists(path)).await {
        Ok(false) => SdInput::Missing,
        Err(_) => SdInput::Failed(Error::SdRead),
        Ok(true) => match Phase(fs.open(path, OpenOptions::new().read(true))).await {
            Err(_) => SdInput::Failed(Error::SdRead),
            Ok(mut file) => {
                let length = usize::try_from(file.metadata().len()).unwrap_or(usize::MAX);
                defmt::info!("SCHEDULER SD config bytes={}", length);
                let mut offset = 0;
                let mut failed = false;
                if length <= MAX_CONFIG_BYTES {
                    while offset < length {
                        match Phase(file.read(fs, &mut bytes[offset..length])).await {
                            Ok(Some(count)) if count != 0 => offset += count,
                            _ => {
                                failed = true;
                                break;
                            }
                        }
                    }
                }
                if Phase(file.close(fs)).await.is_err() {
                    failed = true;
                }
                if length > MAX_CONFIG_BYTES {
                    SdInput::Failed(Error::Capacity)
                } else if failed {
                    SdInput::Failed(Error::SdRead)
                } else {
                    SdInput::File(&bytes[..length])
                }
            }
        },
    }
}

// File seek/read futures must not enlarge every setup poll, including the
// unrelated later StorageService::begin_stream call. Keep this frame separate.
async fn inspect_syslog(fs: &mut Fs) -> (u64, bool) {
    if Phase(sd::observe("syslog.exists", true, fs.exists("/syslog.txt")))
        .await
        .unwrap()
    {
        let mut file = sd::observe(
            "syslog.inspect.open",
            true,
            fs.open("/syslog.txt", OpenOptions::new().read(true)),
        )
        .await
        .unwrap();
        let length = file.metadata().len();
        #[cfg(feature = "inspect-syslog")]
        {
            file.seek(fs, length.saturating_sub(16384)).await.unwrap();
            let mut bytes = [0u8; 128];
            loop {
                let n = file.read(fs, &mut bytes).await.unwrap().unwrap_or(0);
                if n == 0 {
                    break;
                }
                defmt::info!("SD SYSLOG data={=[u8]:02x}", &bytes[..n]);
                embassy_time::Timer::after_millis(60).await;
            }
            defmt::info!("SD SYSLOG END length={}", length);
        }
        let mut tail = [b'\n'];
        if length > 0 {
            sd::observe("syslog.inspect.seek_tail", true, file.seek(fs, length - 1))
                .await
                .unwrap();
            defmt::assert!(
                sd::observe("syslog.inspect.read_tail", true, file.read(fs, &mut tail))
                    .await
                    .unwrap()
                    == Some(1)
            );
        }
        sd::observe("syslog.inspect.close", true, file.close(fs))
            .await
            .unwrap();
        (length, tail[0] != b'\n')
    } else {
        (0, false)
    }
}
#[inline(always)]
fn make_service(device: PartitionedBlockDevice<sd::L4Sd<'static, 'static>>) -> streams::Service {
    streams::Service::new(StorageDriver::new(device), &TIME).unwrap()
}
#[inline(never)]
fn install_service(device: PartitionedBlockDevice<sd::L4Sd<'static, 'static>>) {
    *streams::STORAGE.try_lock().unwrap() = Some(make_service(device));
}
async fn mount_global() {
    sd::observe(
        "storage.mount",
        true,
        streams::STORAGE.lock().await.as_mut().unwrap().mount(),
    )
    .await
    .unwrap();
}
async fn open_log() -> StreamHandle {
    sd::observe(
        "syslog.open_append_or_create",
        true,
        streams::STORAGE
            .lock()
            .await
            .as_mut()
            .unwrap()
            .begin_stream(StreamKind::Log, StorageLayout::Flat),
    )
    .await
    .unwrap()
}
pub async fn unmount() -> PartitionedBlockDevice<sd::L4Sd<'static, 'static>> {
    streams::STORAGE
        .lock()
        .await
        .take()
        .unwrap()
        .into_inner()
        .into_inner()
}
