#![no_std]
#![no_main]
#[path = "../storage/common.rs"]
#[allow(dead_code)]
mod common;
use defmt::unwrap;
use embassy_executor::Spawner;
use embassy_time::Timer;
use raylar_board_v1p0::Board;
use raylar_storage_service::StorageBackend;
use {defmt_rtt as _, panic_probe as _};
#[global_allocator]
static HEAP: embedded_alloc::LlffHeap = embedded_alloc::LlffHeap::empty();

#[embassy_executor::main]
async fn main(_spawner: Spawner) -> ! {
    unsafe {
        embedded_alloc::init!(HEAP, 16 * 1024);
    }
    let Board { sd, .. } = Board::new(embassy_stm32::init(common::mcu_config()));
    let mut backend = common::storage_driver(sd).await;
    unwrap!(backend.mount().await);
    let handle = unwrap!(backend.inner_mut().open_for_read("/syslog.txt").await);
    let mut bytes = [0u8; 1024];
    let mut line = heapless::Vec::<u8, 512>::new();
    let mut matched = 0;
    let mut total = 0;
    loop {
        let length = unwrap!(backend.inner_mut().read(handle, &mut bytes).await);
        if length == 0 {
            break;
        }
        total += length;
        assert!(total <= 64 * 1024 * 1024, "syslog inspection limit");
        for byte in &bytes[..length] {
            if *byte == b'\n' {
                if line.windows(9).any(|word| word == b"Scheduler") {
                    defmt::info!(
                        "SCHEDULER SYSLOG line={=str}",
                        core::str::from_utf8(&line).unwrap_or("invalid UTF-8")
                    );
                    matched += 1;
                }
                line.clear();
            } else {
                let _ = line.push(*byte);
            }
        }
    }
    unwrap!(backend.inner_mut().close_read(handle));
    defmt::info!("SD SYSLOG END length={} scheduler_lines={}", total, matched);
    loop {
        Timer::after_secs(30).await;
    }
}
