//! Remount and read every requested recording without modifying card contents.
#![no_std]
#![no_main]
#[path = "../storage/common.rs"]
#[allow(dead_code)]
mod common;
use defmt::unwrap;
use embassy_executor::Spawner;
use raylar_board_v1p0::Board;
use raylar_storage_service::StorageBackend;
use {defmt_rtt as _, panic_probe as _};
#[global_allocator]
static HEAP: embedded_alloc::LlffHeap = embedded_alloc::LlffHeap::empty();

#[embassy_executor::main]
async fn main(_spawner: Spawner) -> ! {
    unsafe { embedded_alloc::init!(HEAP, 16 * 1024); }
    let Board { sd, .. } = Board::new(embassy_stm32::init(common::mcu_config()));
    let mut backend = common::storage_driver(sd).await;
    unwrap!(backend.mount().await);
    let mut files = 0;
    let mut errors = 0;
    let mut total = 0u64;
    for path in option_env!("U5_MATRIX_PATHS").unwrap_or("").lines().filter(|p| !p.is_empty()) {
        let handle = match backend.inner_mut().open_for_read(path).await {
            Ok(handle) => handle,
            Err(error) => {
                defmt::error!("MATRIX READBACK ERROR path={} error={:?}", path, error);
                errors += 1;
                continue;
            }
        };
        let mut buffer = [0u8; 4096];
        let mut head = [0u8; 1024];
        let mut tail = [0u8; 128];
        let mut length = 0usize;
        let mut checksum = 2166136261u32;
        loop {
            let count = unwrap!(backend.inner_mut().read(handle, &mut buffer).await);
            if count == 0 { break; }
            if length < head.len() {
                let copy = (head.len() - length).min(count);
                head[length..length+copy].copy_from_slice(&buffer[..copy]);
            }
            for byte in &buffer[..count] {
                checksum = (checksum ^ u32::from(*byte)).wrapping_mul(16777619);
            }
            if count >= tail.len() {
                tail.copy_from_slice(&buffer[count-128..count]);
            } else {
                tail.copy_within(count.., 0);
                tail[128-count..].copy_from_slice(&buffer[..count]);
            }
            length += count;
            assert!(length <= 256*1024*1024, "bounded readback file size");
        }
        unwrap!(backend.inner_mut().close_read(handle));
        defmt::info!("MATRIX READBACK FILE path={} bytes={} fnv32={=u32:08x}", path, length, checksum);
        defmt::info!("MATRIX READBACK HEAD path={} bytes={=[u8]:x}", path, &head[..length.min(1024)]);
        defmt::info!("MATRIX READBACK TAIL path={} bytes={=[u8]:x}", path, &tail[128-length.min(128)..]);
        files += 1;
        total += length as u64;
    }
    defmt::info!("MATRIX READBACK COMPLETE files={} errors={} bytes={}", files, errors, total);
    common::pending_forever().await
}
