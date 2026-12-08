//! UART interrupt instrumentation. The HAL's buffered UART only logs FE/NE/ORE;
//! it does not return those flags to Read, so count them before it clears ISR.
#[cfg(feature = "board-l4")]
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
#[cfg(feature = "board-l4")]
use embassy_stm32::interrupt::typelevel::Handler;
use embassy_stm32::usart;
#[cfg(feature = "board-l4")]
pub static ERRORS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "board-l4")]
pub struct Irq<T>(core::marker::PhantomData<T>);
#[cfg(feature = "board-l4")]
impl<T: usart::Instance> Handler<T::Interrupt> for Irq<T> {
    unsafe fn on_interrupt() {
        #[cfg(feature = "board-l4")]
        let status = embassy_stm32::pac::USART2.isr().read();
        if status.fe() || status.ne() || status.ore() || status.pe() {
            ERRORS.fetch_add(1, Relaxed);
        }
    }
}

/// Drain the HAL ring while the receiver is disabled. The outer deadline also
/// bounds continuous noise; a broken line must never stall recording.
pub async fn clear(uart: &mut usart::BufferedUart<'static>) {
    use embedded_io_async::{Read, Write};
    let _ =
        embassy_time::with_timeout(embassy_time::Duration::from_millis(100), uart.flush()).await;
    let _ = embassy_time::with_timeout(embassy_time::Duration::from_millis(500), async {
        let mut bytes = [0u8; 64];
        loop {
            if uart.read(&mut bytes).await.is_err() {
                break;
            }
        }
    })
    .await;
}
