//! Panic-safe retained breadcrumb. No filesystem or executor is needed to
//! save it; the next boot copies it to syslog and clears it after checkpoint.
use core::{fmt, fmt::Write, ptr};
use raylar_logging_service::LogLevel;
const MAGIC: u32 = 0x474e5353;
static REPLAYED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
#[repr(C)]
struct Breadcrumb {
    magic: u32,
    length: u32,
    hash: u32,
    bytes: [u8; 192],
}
#[unsafe(link_section = ".uninit.incident")]
static mut LAST: core::mem::MaybeUninit<Breadcrumb> = core::mem::MaybeUninit::uninit();

pub fn log(level: LogLevel, args: fmt::Arguments<'_>) -> bool {
    #[cfg(feature = "board-l4")]
    if crate::fault::storage_failed() {
        return false;
    }
    #[cfg(feature = "board-u5")]
    if crate::STORAGE_SEVERE.load(core::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    crate::LOGGING
        .register("Incident")
        .log_at(embassy_time::Instant::now(), level, args)
        == raylar_logging_service::LogOutcome::Enqueued
}

pub fn retain(args: fmt::Arguments<'_>) {
    REPLAYED.store(false, core::sync::atomic::Ordering::Relaxed);
    // Leave room for the replay prefix in L4's 192-byte syslog message.
    let mut text = heapless::String::<160>::new();
    let _ = text.write_fmt(args);
    let mut hash = 0u32;
    // Panic/terminal paths only. Publish magic last to reject partial writes.
    unsafe {
        let p = ptr::addr_of_mut!(LAST).cast::<Breadcrumb>();
        ptr::write_volatile(ptr::addr_of_mut!((*p).magic), 0);
        for (i, byte) in text.as_bytes().iter().enumerate() {
            ptr::write_volatile(ptr::addr_of_mut!((*p).bytes).cast::<u8>().add(i), *byte);
            hash = hash.rotate_left(5) ^ u32::from(*byte);
        }
        ptr::write_volatile(ptr::addr_of_mut!((*p).length), text.len() as u32);
        ptr::write_volatile(ptr::addr_of_mut!((*p).hash), hash);
        ptr::write_volatile(ptr::addr_of_mut!((*p).magic), MAGIC);
    }
}

pub fn replay() {
    let mut bytes = [0u8; 192];
    unsafe {
        let p = ptr::addr_of!(LAST).cast::<Breadcrumb>();
        if ptr::read_volatile(ptr::addr_of!((*p).magic)) != MAGIC {
            return;
        }
        let length = ptr::read_volatile(ptr::addr_of!((*p).length)) as usize;
        if length > bytes.len() {
            return;
        }
        let mut hash = 0u32;
        for (i, byte) in bytes[..length].iter_mut().enumerate() {
            *byte = ptr::read_volatile(ptr::addr_of!((*p).bytes).cast::<u8>().add(i));
            hash = hash.rotate_left(5) ^ u32::from(*byte);
        }
        if hash != ptr::read_volatile(ptr::addr_of!((*p).hash)) {
            return;
        }
        if let Ok(text) = core::str::from_utf8(&bytes[..length]) {
            REPLAYED.store(
                log(
                    LogLevel::Error,
                    format_args!("previous_boot fault/panic: {}", text),
                ),
                core::sync::atomic::Ordering::Relaxed,
            );
        }
    }
}

pub fn checkpointed() {
    if !REPLAYED.swap(false, core::sync::atomic::Ordering::Relaxed) {
        return;
    }
    unsafe {
        let p = ptr::addr_of_mut!(LAST).cast::<Breadcrumb>();
        ptr::write_volatile(ptr::addr_of_mut!((*p).magic), 0);
    }
}

#[cfg(feature = "board-u5")]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    retain(format_args!("panic {}", info));
    log(LogLevel::Error, format_args!("panic {}", info));
    cortex_m::interrupt::disable();
    loop {
        cortex_m::asm::bkpt();
    }
}

#[cfg(feature = "board-u5")]
#[defmt::panic_handler]
fn defmt_panic() -> ! {
    retain(format_args!("defmt panic latch"));
    log(LogLevel::Error, format_args!("defmt panic latch"));
    cortex_m::interrupt::disable();
    loop {
        cortex_m::asm::bkpt();
    }
}
