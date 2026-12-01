#![no_std]
#![no_main]

#[path = "../storage/common.rs"]
#[allow(dead_code)]
mod common;

use aardwolf_common::{
    configuration::{apply, Capabilities, Settings},
    rpc::registry,
};
use defmt::unwrap;
use embassy_executor::Spawner;
use embassy_time::Timer;
use raylar_board_v1p0::Board;
use raylar_config_service::{
    persistence::Journal, u5::U5Flash, Persistence, SdInput, Snapshot, Source,
};
use raylar_storage_service::StorageBackend;
use {defmt_rtt as _, panic_probe as _};

#[global_allocator]
static HEAP: embedded_alloc::LlffHeap = embedded_alloc::LlffHeap::empty();
const SENTINEL: &[u8] = br#"{"schema_version":1,"audio":{"enabled":false,"sampling_rate_hz":48000,"channel_count":1},"recording":{"format":"wav"}}"#;

fn boot(
    input: SdInput<'_>,
    journal: &mut Journal<U5Flash<'_>>,
) -> (Settings, raylar_config_service::Report) {
    apply(input, journal, Capabilities::U5).expect("configuration boot")
}

async fn save(backend: &mut common::BoardStorageBackend, path: &str, bytes: &[u8]) {
    let handle = unwrap!(backend.create_new_at(path, None).await).expect("test file supported");
    unwrap!(backend.append(handle, bytes).await);
    unwrap!(backend.flush(handle).await);
    unwrap!(backend.close(handle).await);
}

async fn fixture(
    backend: &mut common::BoardStorageBackend,
    journal: &mut Journal<U5Flash<'_>>,
    suffix: &str,
    bytes: &[u8],
) -> (Settings, raylar_config_service::Report) {
    use core::fmt::Write;
    let mut path = heapless::String::<96>::new();
    unwrap!(write!(
        path,
        "/cfgtest-{}-{}.json",
        env!("CONFIG_TEST_ID"),
        suffix
    ));
    save(backend, &path, bytes).await;
    let mut readback = [0; raylar_config_service::MAX_CONFIG_BYTES];
    let length = unwrap!(
        backend
            .inner_mut()
            .read_file_bounded(&path, &mut readback)
            .await
    )
    .expect("fixture exists");
    assert_eq!(&readback[..length], bytes);
    boot(SdInput::File(&readback[..length]), journal)
}

#[embassy_executor::main]
async fn main(_spawner: Spawner) -> ! {
    // Only the existing SD stack needs an allocator. The service is heapless.
    unsafe {
        embedded_alloc::init!(HEAP, 16 * 1024);
    }
    let Board { sd, flash, .. } = Board::new(embassy_stm32::init(common::mcu_config()));
    defmt::info!("CONFIG TARGET START id={}", env!("CONFIG_TEST_ID"));
    let mut journal = Journal::new(U5Flash::new(flash).expect("U595 geometry"));
    // This restoration runs before SD initialization on BOTH sides of reset.
    let (initial, report) = boot(SdInput::Missing, &mut journal);
    defmt::info!(
        "CONFIG restored before SD source={:?}",
        defmt::Debug2Format(&report.source)
    );
    let mut backend = common::storage_driver(sd).await;
    unwrap!(backend.mount().await);
    use core::fmt::Write;
    let mut backup = heapless::String::<96>::new();
    unwrap!(write!(
        backup,
        "/cfgtest-{}-backup.bin",
        env!("CONFIG_TEST_ID")
    ));
    let mut bytes = [0; raylar_config_service::MAX_CONFIG_BYTES];
    if let Some(length) = unwrap!(
        backend
            .inner_mut()
            .read_file_bounded(&backup, &mut bytes)
            .await
    ) {
        assert_eq!(report.source, Source::Flash);
        let expected = aardwolf_common::configuration::manager()
            .resolve(SENTINEL, &registry(), &Capabilities::U5)
            .expect("sentinel");
        assert_eq!(initial.snapshot(), expected);
        // Restore the original complete configuration, retaining test evidence.
        let original = Snapshot::decode(&bytes[..length], &registry()).expect("saved original");
        journal
            .persist(&original.encode().expect("encode original"))
            .expect("restore original");
        let (_, restored) = boot(SdInput::Missing, &mut journal);
        assert_eq!(restored.snapshot, original);
        defmt::info!("CONFIG TARGET PASS sd=real rpc=shared flash=real reset_restore=pass original_restored=true");
        loop {
            Timer::after_secs(5).await;
        }
    }
    save(
        &mut backend,
        &backup,
        &report.snapshot.encode().expect("backup snapshot"),
    )
    .await;
    let (_, first) = fixture(&mut backend, &mut journal, "first", SENTINEL).await;
    assert_eq!(first.source, Source::SdCard);
    let partial = br#"{"schema_version":1,"audio":{"sampling_rate_hz":8000,"channel_count":1}}"#;
    let (selected, partial_report) = fixture(&mut backend, &mut journal, "partial", partial).await;
    assert!(selected.audio.enabled);
    assert_eq!(selected.recording, Settings::compiled().recording);
    assert_eq!(selected.audio.sampling_rate_hz, 8000);
    let (_, repeat) = boot(SdInput::File(partial), &mut journal);
    assert!(matches!(repeat.persistence, Persistence::Unchanged { .. }));
    let (_, invalid) = fixture(
        &mut backend,
        &mut journal,
        "invalid",
        br#"{"schema_version":1,"audio":{"sampling_rate_hz":123}}"#,
    )
    .await;
    assert_eq!(invalid.source, Source::Flash);
    assert!(invalid.sd_error.is_some());
    assert_eq!(invalid.snapshot, partial_report.snapshot);
    let explicit = br#"{"schema_version":1,"audio":{"sampling_rate_hz":8000,"channel_count":4},"recording":{"format":"wav"},"rpc_calls":[{"rpc":"audio.set_enabled(false)"}]}"#;
    let (selected, explicit_report) =
        fixture(&mut backend, &mut journal, "explicit", explicit).await;
    assert_eq!(explicit_report.source, Source::SdCard);
    assert!(!selected.audio.enabled);
    assert_eq!(selected.audio.channel_count, 4);
    let (_, final_report) = fixture(&mut backend, &mut journal, "reset", SENTINEL).await;
    assert_eq!(final_report.source, Source::SdCard);
    defmt::info!("CONFIG TARGET PHASE1 PASS resetting for flash restoration without SD source");
    Timer::after_millis(500).await;
    cortex_m::peripheral::SCB::sys_reset();
}
