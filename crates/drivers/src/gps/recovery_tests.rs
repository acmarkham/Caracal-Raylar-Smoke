use super::*;
use core::sync::atomic::AtomicBool;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use embedded_io_async::ErrorType;

struct SilentUart;

struct CountPower<'a>(&'a AtomicU32);
impl GpsPowerControl for CountPower<'_> {
    type Error = core::convert::Infallible;
    fn set_enabled(&mut self, enabled: bool) -> Result<(), Self::Error> {
        if !enabled {
            self.0.fetch_add(1, Relaxed);
        }
        Ok(())
    }
    fn set_reset_asserted(&mut self, _: bool) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[test]
fn receiver_managed_power_keeps_tracking_through_timeouts_and_calibration_until_stop() {
    let commands = Channel::<GpsMutex, GpsCommand, 8>::new();
    let events = Channel::<GpsMutex, ManagerEvent, 8>::new();
    let serial = Channel::<GpsMutex, SerialRequest, 8>::new();
    let stats = Watch::<GpsMutex, GpsStats, 2>::new();
    let off_count = AtomicU32::new(0);
    let mut power = CountPower(&off_count);
    let mut first_search = true;
    let mut calibration_pending = true;
    let config = GpsConfig {
        duty_cycle: false,
        gps_on_time: Duration::from_millis(2),
        gps_off_time: Duration::from_millis(2),
        first_search_time: Duration::from_millis(5),
        search_time: Duration::from_millis(5),
        power_settle_time: Duration::from_millis(1),
        wait_for_frequency_calibration_lock: true,
        module_commands: GpsModuleCommands {
            standby: None,
            wake: None,
            hot_start: None,
            warm_start: None,
            cold_start: None,
        },
        ..Default::default()
    };
    embassy_futures::block_on(async {
        let command_rx = commands.receiver();
        let event_rx = events.receiver();
        let serial_tx = serial.sender();
        let stats_tx = stats.sender();
        let run = run_search_cycle(
            &mut power,
            &command_rx,
            &event_rx,
            &serial_tx,
            &stats_tx,
            &config,
            &mut first_search,
            &mut calibration_pending,
            StartMode::Hot,
        );
        let test = async {
            Timer::after_millis(30).await;
            assert!(stats.try_get().unwrap().num_search_timeouts > 0);
            assert_eq!(
                off_count.load(Relaxed),
                0,
                "no off interval on failed acquisition"
            );
            with_timeout(Duration::from_secs(2), async {
                while stats.try_get().unwrap().operating_state != OperatingState::Calibrating {
                    let _ = events.try_send(ManagerEvent::FixAcquired);
                    Timer::after_millis(1).await;
                }
            })
            .await
            .unwrap();
            commands.send(GpsCommand::FrequencyCalibrationLocked).await;
            Timer::after_millis(30).await;
            let state = stats.try_get().unwrap();
            assert!(state.initial_calibration_complete);
            assert_eq!(state.operating_state, OperatingState::Acquired);
            assert!(state.powered);
            assert_eq!(
                off_count.load(Relaxed),
                0,
                "no scheduled hardware sleep after lock"
            );
            commands.send(GpsCommand::Stop).await;
        };
        with_timeout(
            Duration::from_secs(3),
            embassy_futures::join::join(run, test),
        )
        .await
        .unwrap();
    });
    assert_eq!(
        off_count.load(Relaxed),
        1,
        "explicit Stop still powers down"
    );
    assert_eq!(
        stats.try_get().unwrap().operating_state,
        OperatingState::Off
    );
}

impl ErrorType for SilentUart {
    type Error = core::convert::Infallible;
}

struct ColdStart<'a> {
    powered: &'a AtomicBool,
    pending: &'a AtomicBool,
    completed: &'a AtomicU32,
}
impl GpsRecovery<SilentUart> for ColdStart<'_> {
    fn enabled(&self) -> bool {
        self.powered.load(Relaxed)
    }
    fn initialization_pending(&self) -> bool {
        self.enabled() && self.pending.load(Relaxed)
    }
    async fn initialize_transport(&mut self, _: &mut SilentUart) -> bool {
        // Longer than the cancellable UART read deadline: configuration must
        // complete outside that deadline, even before oscillator calibration.
        Timer::after_millis(20).await;
        self.completed.fetch_add(1, Relaxed);
        self.pending.store(false, Relaxed);
        true
    }
    async fn recover(&mut self, _: &mut SilentUart) -> bool {
        panic!("cold wake must not depend on fault recovery or calibration");
    }
}

#[test]
fn cold_initialization_runs_once_per_power_on_outside_read_timeout() {
    extern crate std;
    let resources: &'static GpsResources =
        std::boxed::Box::leak(std::boxed::Box::new(GpsResources::new()));
    let powered = AtomicBool::new(false);
    let pending = AtomicBool::new(true);
    let completed = AtomicU32::new(0);
    embassy_futures::block_on(async {
        let mut uart = SilentUart;
        let serial = serial_rx_task(
            &mut uart,
            resources,
            Duration::from_millis(1),
            ColdStart {
                powered: &powered,
                pending: &pending,
                completed: &completed,
            },
            Duration::from_millis(5),
        );
        let test = async {
            Timer::after_millis(25).await;
            assert_eq!(completed.load(Relaxed), 0, "no initialization while off");
            for cycle in 1..=2 {
                pending.store(true, Relaxed);
                powered.store(true, Relaxed);
                for _ in 0..100 {
                    Timer::after_millis(1).await;
                    if completed.load(Relaxed) == cycle {
                        break;
                    }
                }
                assert_eq!(completed.load(Relaxed), cycle);
                Timer::after_millis(25).await;
                assert_eq!(
                    completed.load(Relaxed),
                    cycle,
                    "initialize only once per wake"
                );
                powered.store(false, Relaxed);
                Timer::after_millis(5).await;
            }
            assert!(!resources.stats().initial_calibration_complete);
            assert!(resources.latest_time_correlation().is_none());
        };
        embassy_futures::select::select(serial, test).await;
    });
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

struct NoErrorRecovery<'a>(&'a AtomicU32);
impl GpsRecovery<SilentUart> for NoErrorRecovery<'_> {
    fn valid_messages(&self) -> u32 {
        // Model continuing valid UBX traffic alongside UART error bursts.
        Instant::now().as_millis() as u32
    }
    fn recover_on_errors(&self) -> bool {
        false
    }
    fn hardware_errors(&self) -> u32 {
        1000
    }
    async fn recover(&mut self, _: &mut SilentUart) -> bool {
        self.0.fetch_add(1, Relaxed);
        true
    }
}

#[test]
fn uart_errors_do_not_restart_acquisition_when_board_opts_out() {
    extern crate std;
    let resources: &'static GpsResources =
        std::boxed::Box::leak(std::boxed::Box::new(GpsResources::new()));
    resources.stats.sender().send(GpsStats {
        operating_state: OperatingState::Reacquiring,
        initial_calibration_complete: true,
        ..Default::default()
    });
    let attempts = AtomicU32::new(0);
    embassy_futures::block_on(async {
        let mut uart = SilentUart;
        let serial = serial_rx_task(
            &mut uart,
            resources,
            Duration::from_millis(1),
            NoErrorRecovery(&attempts),
            Duration::from_millis(5),
        );
        let test = async {
            // Introduce errors after calibration establishes its baseline.
            Timer::after_millis(10).await;
            resources.stats.sender().send_modify(|slot| {
                slot.as_mut().unwrap().num_uart_errors += 100;
            });
            Timer::after_millis(30).await;
            assert_eq!(attempts.load(Relaxed), 0);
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
