//! Bench-only SD provisioning/readback helper; never writes configuration flash.
#![no_std]
#![no_main]

use aardwolf::{
    configuration::{self, Capabilities},
    rpc::registry,
};
use caracal_evo::{sd, stack_probe};
use core::sync::atomic::Ordering::Relaxed;
use defmt::unwrap;
use defmt_rtt as _;
use embassy_executor::Spawner;
use embassy_stm32::{
    rcc::{self, *},
    sdmmc::{
        sd::{CmdBlock, StorageDevice},
        Config as SdConfig, Sdmmc,
    },
    time::Hertz,
};
use embassy_time::Timer;
use raylar_config_service::{l4::L4Flash, persistence::Journal, SdInput};
use raylar_drivers::storage::{detect_exfat_volume, PartitionedBlockDevice, StorageDriver};
use static_cell::StaticCell;

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    defmt::error!("L4 SD helper panicked at {}", defmt::Display2Format(info));
    loop {
        cortex_m::asm::bkpt();
    }
}

#[global_allocator]
static HEAP: embedded_alloc::LlffHeap = embedded_alloc::LlffHeap::empty();
static SDMMC: StaticCell<Sdmmc<'static>> = StaticCell::new();
type Driver = StorageDriver<PartitionedBlockDevice<sd::L4Sd<'static, 'static>>, 512, 1>;
const CONFIG: &[u8] = match option_env!("AARDWOLF_SD_CONFIG_JSON") {
    Some(json) => json.as_bytes(),
    None => include_bytes!("../../../docs/scheduler/sd-config.caracal"),
};
const CONFIG_PATH: &str = match option_env!("AARDWOLF_SD_CONFIG_PATH") {
    Some(path) => path,
    None => "/config.caracal",
};
const BACKUP: &str = "/scheduler-l4-sd-before.bin";

// Keep filesystem operation polling frames separate on the 32 KiB SRAM2 stack.
struct Phase<F>(F);
impl<F: core::future::Future> core::future::Future for Phase<F> {
    type Output = F::Output;
    #[inline(never)]
    fn poll(
        self: core::pin::Pin<&mut Self>,
        cx: &mut core::task::Context<'_>,
    ) -> core::task::Poll<Self::Output> {
        // SAFETY: the pinned inner future is never moved or replaced.
        unsafe { self.map_unchecked_mut(|s| &mut s.0) }.poll(cx)
    }
}

async fn save(driver: &mut Driver, path: &str, bytes: &[u8]) {
    let handle = unwrap!(Phase(driver.create_new_at(path, None)).await);
    unwrap!(Phase(driver.append(handle, bytes)).await);
    unwrap!(Phase(driver.flush(handle)).await);
    unwrap!(Phase(driver.close(handle)).await);
}

#[inline(never)]
fn read_original(
    flash: embassy_stm32::Peri<'static, embassy_stm32::peripherals::FLASH>,
) -> raylar_config_service::Snapshot {
    let mut journal = Journal::new(L4Flash::new(flash).expect("L476 flash geometry"));
    let (_, report) = configuration::apply(SdInput::Missing, &mut journal, Capabilities::L4)
        .expect("read original configuration");
    defmt::info!(
        "SCHEDULER L4 original source={:?}",
        defmt::Debug2Format(&report.source)
    );
    report.snapshot
}

#[inline(never)]
fn make_driver(device: PartitionedBlockDevice<sd::L4Sd<'static, 'static>>) -> Driver {
    Driver::new(device)
}

async fn provision(driver: &mut Driver, original: &raylar_config_service::Snapshot) {
    let candidate = configuration::manager()
        .resolve(CONFIG, &registry(), &Capabilities::L4)
        .expect("validate SD fixture without invocation");
    let schedule = candidate.schedule().expect("fixture schedule");
    defmt::info!(
        "SCHEDULER SD planned revision={} checksum=0x{:08x} slots={} bytes={}",
        schedule.revision,
        schedule.checksum().unwrap(),
        schedule.slots_per_period,
        CONFIG.len()
    );
    let mut bytes = [0u8; raylar_config_service::MAX_CONFIG_BYTES];
    if unwrap!(Phase(driver.read_file_bounded(BACKUP, &mut bytes)).await).is_none() {
        Phase(save(driver, BACKUP, &original.encode().unwrap())).await;
        defmt::info!(
            "SCHEDULER SD original L4 flash configuration backed up to {}",
            BACKUP
        );
    } else {
        defmt::info!("SCHEDULER SD existing backup retained at {}", BACKUP);
    }
    if let Some(length) = unwrap!(Phase(driver.read_file_bounded(CONFIG_PATH, &mut bytes)).await) {
        assert_eq!(
            &bytes[..length],
            CONFIG,
            "existing config differs; preserved without overwrite"
        );
        defmt::info!("SCHEDULER SD existing matching config.caracal retained");
    } else {
        Phase(save(driver, CONFIG_PATH, CONFIG)).await;
        defmt::info!("SCHEDULER SD config.caracal written and closed");
    }
    let length = unwrap!(Phase(driver.read_file_bounded(CONFIG_PATH, &mut bytes)).await)
        .expect("SD config present");
    assert_eq!(&bytes[..length], CONFIG);
    assert_eq!(
        configuration::manager()
            .resolve(&bytes[..length], &registry(), &Capabilities::L4)
            .unwrap(),
        candidate
    );
    defmt::info!(
        "SCHEDULER SD PROVISION PASS path={} readback_bytes={} flash_unchanged=true",
        CONFIG_PATH,
        length
    );
}

async fn inspect(driver: &mut Driver) {
    let handle = match Phase(driver.open_for_read("/syslog.txt")).await {
        Ok(handle) => handle,
        Err(raylar_drivers::storage::StorageError::FileNotFound) => {
            defmt::info!("SD SYSLOG END length=0 scheduler_lines=0");
            return;
        }
        Err(error) => defmt::panic!("open syslog: {}", error),
    };
    let mut bytes = [0u8; 1024];
    let mut line = heapless::Vec::<u8, 512>::new();
    let mut matched = 0;
    let mut total = 0;
    loop {
        let count = unwrap!(Phase(driver.read(handle, &mut bytes)).await);
        if count == 0 {
            break;
        }
        total += count;
        assert!(total <= 64 * 1024 * 1024, "syslog inspection limit");
        for byte in &bytes[..count] {
            if *byte == b'\n' {
                if line.windows(9).any(|word| word == b"Scheduler") {
                    defmt::info!(
                        "SCHEDULER SYSLOG line={=str}",
                        core::str::from_utf8(&line).unwrap()
                    );
                    matched += 1;
                }
                line.clear();
            } else {
                let _ = line.push(*byte);
            }
        }
    }
    unwrap!(driver.close_read(handle));
    defmt::info!("SD SYSLOG END length={} scheduler_lines={}", total, matched);
}

// Optional read-only export from a fresh mount, for independent host decoding.
async fn export(driver: &mut Driver, path: &str) {
    let handle = unwrap!(Phase(driver.open_for_read(path)).await);
    let mut bytes = [0u8; 256];
    let mut offset = 0;
    loop {
        let count = unwrap!(Phase(driver.read(handle, &mut bytes)).await);
        if count == 0 {
            break;
        }
        defmt::info!(
            "SD EXPORT path={} offset={} data={=[u8]:02x}",
            path,
            offset,
            &bytes[..count]
        );
        offset += count;
        Timer::after_millis(8).await;
    }
    unwrap!(driver.close_read(handle));
    defmt::info!("SD EXPORT END path={} bytes={}", path, offset);
}

#[embassy_executor::main]
async fn main(_spawner: Spawner) -> ! {
    stack_probe::initialize();
    unsafe {
        embedded_alloc::init!(HEAP, 16 * 1024);
    }
    let mut config = embassy_stm32::Config::default();
    config.rcc.hse = Some(Hse {
        freq: Hertz(16_000_000),
        mode: HseMode::Oscillator,
    });
    config.rcc.pll = Some(Pll {
        source: PllSource::HSE,
        prediv: PllPreDiv::DIV2,
        mul: PllMul::MUL20,
        divp: None,
        divq: None,
        divr: Some(PllRDiv::DIV2),
    });
    config.rcc.pllsai1 = Some(Pll {
        source: PllSource::HSE,
        prediv: PllPreDiv::DIV2,
        mul: PllMul::MUL12,
        divp: None,
        divq: Some(PllQDiv::DIV2),
        divr: None,
    });
    config.rcc.sys = Sysclk::PLL1_R;
    config.rcc.mux.clk48sel = rcc::mux::Clk48sel::PLLSAI1_Q;
    config.rcc.ls = LsConfig::off();
    let p = embassy_stm32::init(config);
    let original = read_original(p.FLASH);
    let mut sd_config = SdConfig::default();
    sd_config.data_transfer_timeout = 24_000_000;
    let sdmmc = SDMMC.init(Sdmmc::new_4bit(
        p.SDMMC1,
        p.DMA2_CH5,
        sd::Irqs,
        p.PC12,
        p.PD2,
        p.PC8,
        p.PC9,
        p.PC10,
        p.PC11,
        sd_config,
    ));
    let mut command = CmdBlock::new();
    let card = unwrap!(StorageDevice::new_sd_card(sdmmc, &mut command, Hertz(24_000_000)).await);
    defmt::info!("SCHEDULER L4 SD serial={:08x}", card.card().cid.serial());
    let mut raw = sd::L4Sd::new(card);
    let volume = unwrap!(detect_exfat_volume(&mut raw).await);
    sd::WRITE_ALLOWED.store(true, Relaxed);
    let mut driver = make_driver(PartitionedBlockDevice::new(raw, volume));
    unwrap!(Phase(driver.mount()).await);
    if option_env!("AARDWOLF_SD_INSPECT_ONLY").is_none() {
        Phase(provision(&mut driver, &original)).await;
    }
    if let Some(paths) = option_env!("AARDWOLF_SD_EXPORT_PATHS") {
        for path in paths.split(';').filter(|path| !path.is_empty()) {
            Phase(export(&mut driver, path)).await;
        }
    }
    Phase(inspect(&mut driver)).await;
    stack_probe::check("sd_helper_complete");
    loop {
        Timer::after_secs(30).await;
    }
}
