#![no_std]
#![no_main]

#[path = "../storage/common.rs"]
#[allow(dead_code)]
mod common;
use aardwolf_common::{
    configuration::{self, Capabilities},
    rpc::registry,
};
use defmt::unwrap;
use embassy_executor::Spawner;
use embassy_time::Timer;
use raylar_board_v1p0::Board;
use raylar_config_service::{persistence::Journal, u5::U5Flash, SdInput};
use raylar_storage_service::StorageBackend;
use {defmt_rtt as _, panic_probe as _};

#[global_allocator]
static HEAP: embedded_alloc::LlffHeap = embedded_alloc::LlffHeap::empty();
const CONFIG: &[u8] = include_bytes!("../../docs/scheduler/sd-config.caracal");
const BACKUP: &str = "/scheduler-sd-before.bin";

async fn save(backend: &mut common::BoardStorageBackend, path: &str, bytes: &[u8]) {
    let handle = unwrap!(backend.create_new_at(path, None).await).expect("exclusive file creation");
    unwrap!(backend.append(handle, bytes).await);
    unwrap!(backend.flush(handle).await);
    unwrap!(backend.close(handle).await);
}

#[embassy_executor::main]
async fn main(_spawner: Spawner) -> ! {
    unsafe {
        embedded_alloc::init!(HEAP, 16 * 1024);
    }
    let Board { sd, flash, .. } = Board::new(embassy_stm32::init(common::mcu_config()));
    defmt::info!("SCHEDULER SD PROVISION START path=/config.caracal");
    let mut journal = Journal::new(U5Flash::new(flash).expect("flash geometry"));
    let (_, original) = configuration::apply(SdInput::Missing, &mut journal, Capabilities::U5)
        .expect("read original configuration");
    let candidate = configuration::manager()
        .resolve(CONFIG, &registry(), &Capabilities::U5)
        .expect("validate SD fixture without invocation");
    let schedule = candidate.schedule().expect("fixture schedule");
    defmt::info!(
        "SCHEDULER SD planned revision={} checksum=0x{:08x} slots={} bytes={}",
        schedule.revision,
        schedule.checksum().unwrap(),
        schedule.slots_per_period,
        CONFIG.len()
    );
    let mut backend = common::storage_driver(sd).await;
    unwrap!(backend.mount().await);
    let mut bytes = [0u8; raylar_config_service::MAX_CONFIG_BYTES];
    if unwrap!(
        backend
            .inner_mut()
            .read_file_bounded(BACKUP, &mut bytes)
            .await
    )
    .is_none()
    {
        save(&mut backend, BACKUP, &original.snapshot.encode().unwrap()).await;
        defmt::info!(
            "SCHEDULER SD original flash configuration backed up to {}",
            BACKUP
        );
    } else {
        defmt::info!("SCHEDULER SD existing backup retained at {}", BACKUP);
    }
    if let Some(length) = unwrap!(
        backend
            .inner_mut()
            .read_file_bounded("/config.caracal", &mut bytes)
            .await
    ) {
        assert_eq!(
            &bytes[..length],
            CONFIG,
            "existing config.caracal differs; preserved without overwrite"
        );
        defmt::info!("SCHEDULER SD existing matching config.caracal retained");
    } else {
        save(&mut backend, "/config.caracal", CONFIG).await;
        defmt::info!("SCHEDULER SD config.caracal written and closed");
    }
    let length = unwrap!(
        backend
            .inner_mut()
            .read_file_bounded("/config.caracal", &mut bytes)
            .await
    )
    .expect("SD config present");
    assert_eq!(&bytes[..length], CONFIG);
    let restored = configuration::manager()
        .resolve(&bytes[..length], &registry(), &Capabilities::U5)
        .expect("readback config validation");
    assert_eq!(restored, candidate);
    defmt::info!(
        "SCHEDULER SD PROVISION PASS path=/config.caracal readback_bytes={} flash_unchanged=true",
        length
    );
    loop {
        Timer::after_secs(30).await;
    }
}
