use super::*;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use embedded_io_async::ErrorType;

struct SilentUart;
impl ErrorType for SilentUart {
    type Error = core::convert::Infallible;
}
impl Read for SilentUart {
    async fn read(&mut self, _: &mut [u8]) -> Result<usize, Self::Error> {
        core::future::pending().await
    }
}
impl Write for SilentUart {
    async fn write(&mut self, bytes: &[u8]) -> Result<usize, Self::Error> {
        Ok(bytes.len())
    }
    async fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}
struct FailingRecovery<'a>(&'a AtomicU32);
impl GpsRecovery<SilentUart> for FailingRecovery<'_> {
    fn requested(&self) -> bool {
        self.0.load(Relaxed) == 0
    }
    async fn recover(&mut self, _: &mut SilentUart) -> bool {
        self.0.fetch_add(1, Relaxed);
        false
    }
}

struct NoisySuccessfulRecovery<'a> {
    attempts: &'a AtomicU32,
    errors: &'a AtomicU32,
}
impl GpsRecovery<SilentUart> for NoisySuccessfulRecovery<'_> {
    fn requested(&self) -> bool { self.attempts.load(Relaxed) == 0 }
    fn hardware_errors(&self) -> u32 { self.errors.load(Relaxed) }
    async fn recover(&mut self, _: &mut SilentUart) -> bool {
        // Simulate the wrong-baud scan that previously retriggered recovery.
        self.errors.fetch_add(128, Relaxed);
        self.attempts.fetch_add(1, Relaxed);
        true
    }
}

#[test]
fn scan_and_settling_errors_do_not_retrigger_but_new_errors_do() {
    extern crate std;
    let resources: &'static GpsResources = std::boxed::Box::leak(std::boxed::Box::new(GpsResources::new()));
    let attempts = AtomicU32::new(0);
    let errors = AtomicU32::new(0);
    resources.stats.sender().send(GpsStats {
        initial_calibration_complete: true,
        operating_state: OperatingState::Standby,
        ..Default::default()
    });
    embassy_futures::block_on(async {
        let mut uart = SilentUart;
        let serial = serial_rx_task(&mut uart, resources, Duration::from_millis(1),
            NoisySuccessfulRecovery { attempts: &attempts, errors: &errors }, Duration::from_millis(20));
        let test = async {
            with_timeout(Duration::from_secs(1), async {
                while attempts.load(Relaxed) == 0 { Timer::after_millis(1).await; }
            }).await.expect("initial requested recovery");
            // Profile-change error interrupts can arrive after recover returns.
            errors.fetch_add(64, Relaxed);
            Timer::after_millis(80).await;
            assert_eq!(attempts.load(Relaxed), 1, "recovery's own errors must not cause a loop");
            errors.fetch_add(8, Relaxed);
            with_timeout(Duration::from_secs(1), async {
                while attempts.load(Relaxed) < 2 { Timer::after_millis(1).await; }
            }).await.expect("new errors must still trigger recovery");
        };
        embassy_futures::select::select(serial, test).await;
    });
}

#[test]
fn missing_uart_with_continuing_pps_retries_only_after_calibration() {
    extern crate std;
    let resources: &'static GpsResources =
        std::boxed::Box::leak(std::boxed::Box::new(GpsResources::new()));
    let attempts = AtomicU32::new(0);
    let stats = resources.stats.sender();
    stats.send(GpsStats {
        operating_state: OperatingState::Reacquiring,
        num_pps_events: 100,
        ..Default::default()
    });
    embassy_futures::block_on(async {
        let mut uart = SilentUart;
        let serial = serial_rx_task(
            &mut uart,
            resources,
            Duration::from_millis(1),
            FailingRecovery(&attempts),
            Duration::from_millis(5),
        );
        let test = async {
            Timer::after_millis(15).await;
            assert_eq!(
                attempts.load(Relaxed),
                0,
                "recovery must wait for first calibration"
            );
            stats.send_modify(|slot| {
                slot.as_mut().unwrap().initial_calibration_complete = true;
            });
            for _ in 0..100 {
                stats.send_modify(|slot| {
                    slot.as_mut().unwrap().num_pps_events += 1;
                });
                Timer::after_millis(1).await;
                if attempts.load(Relaxed) >= 2 {
                    break;
                }
            }
            assert!(
                attempts.load(Relaxed) >= 2,
                "failed recovery must retry without another request"
            );
            assert!(resources.stats().initial_calibration_complete);
            assert!(resources.stats().num_pps_events > 100);
            assert!(
                resources.latest_time_correlation().is_none(),
                "PPS alone must not manufacture UTC"
            );
        };
        embassy_futures::select::select(serial, test).await;
    });
}
