//! Autodetected u-blox transport. Shared GpsDriver owns duty cycling.
use crate::{gnss_diagnostics, streams, GPS, LOCATION, TIME};
use aardwolf::config::{GpsSleepMode, GPS_SLEEP_MODE};
use aardwolf::gnss_acquisition::{Acquisition, SFRBX_OFF};
use aardwolf::gnss_power;
use aardwolf::gnss_profile::{self, Receiver};
use aardwolf::gnss_time::{self, GpsTime, PpsTrust, Timing};
use caracal_evo::capture;
use core::convert::Infallible;
use core::num::NonZeroU64;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use core::{cell::RefCell, fmt::Write as _};
use embassy_stm32::{
    bind_interrupts,
    usart::{self, BufferedUart},
};
use embassy_time::{with_timeout, Duration, Instant, Timer};
use embedded_io_async::{ErrorType, Read, Write};
use raylar_drivers::gps::{
    self,
    ublox::{self, BoundedFramer, Frame},
};

pub static RECOVER: AtomicBool = AtomicBool::new(false);
static RECOVERING: AtomicBool = AtomicBool::new(false);
static RECOVERY_EPOCH: AtomicU32 = AtomicU32::new(0);
struct RecoveryGuard;
impl Drop for RecoveryGuard {
    fn drop(&mut self) {
        RECOVERY_EPOCH.fetch_add(1, Relaxed);
        RECOVERING.store(false, Relaxed);
    }
}
static VALID_MESSAGES: AtomicU32 = AtomicU32::new(0);
pub static RX_BYTES: AtomicU32 = AtomicU32::new(0);
pub static UART_ERRORS: AtomicU32 = AtomicU32::new(0);
pub static FRAME_ERRORS: AtomicU32 = AtomicU32::new(0);
pub static VERSIONS: AtomicU32 = AtomicU32::new(0);
pub static PVT_FIXES: AtomicU32 = AtomicU32::new(0);
pub static SLEEPS: AtomicU32 = AtomicU32::new(0);
pub static WAKES: AtomicU32 = AtomicU32::new(0);
pub static ASLEEP: AtomicBool = AtomicBool::new(false);
static GPS_TIME_FLAGS: AtomicU32 = AtomicU32::new(0);
static PPS_TRUST: embassy_sync::blocking_mutex::Mutex<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    RefCell<PpsTrust>,
> = embassy_sync::blocking_mutex::Mutex::new(RefCell::new(PpsTrust::new()));
static INITIALIZE_PENDING: AtomicBool = AtomicBool::new(false);
pub static PROFILE_VALID: AtomicBool = AtomicBool::new(false);
pub static DETECTED_BAUD: AtomicU32 = AtomicU32::new(0);
pub static BENCH_FINISH: AtomicBool = AtomicBool::new(false);
pub static VERSION: embassy_sync::blocking_mutex::Mutex<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    RefCell<heapless::String<64>>,
> = embassy_sync::blocking_mutex::Mutex::new(RefCell::new(heapless::String::new()));
bind_interrupts!(pub struct Irqs {
    USART2 => crate::gnss_recovery::Irq<embassy_stm32::peripherals::USART2>, usart::BufferedInterruptHandler<embassy_stm32::peripherals::USART2>;
    TIM3 => capture::Handler;
});

/// The manager and serial recovery coroutine share the pin within one task.
/// The UART retains ownership of PA2/PA3. Only its GPIO mux is disconnected
/// during power transitions; no second HAL pin owner is created.
pub fn uart_pins_connected(connected: bool) {
    use embassy_stm32::pac::{self, gpio::vals};
    cortex_m::interrupt::free(|_| {
        pac::RCC.ahb2enr().modify(|w| w.set_gpioaen(true));
        let gpio = pac::GPIOA;
        for pin in [2, 3] {
            // Remove the awake RX pull-down as well as the TX output driver.
            gpio.moder()
                .modify(|w| w.set_moder(pin, vals::Moder::ANALOG));
            gpio.pupdr()
                .modify(|w| w.set_pupdr(pin, vals::Pupdr::FLOATING));
            if connected {
                gpio.afr(0).modify(|w| w.set_afr(pin, 7)); // USART2
                gpio.otyper().modify(|w| w.set_ot(pin, vals::Ot::PUSH_PULL));
                gpio.ospeedr()
                    .modify(|w| w.set_ospeedr(pin, vals::Ospeedr::MEDIUM_SPEED));
                if pin == 3 {
                    gpio.pupdr()
                        .modify(|w| w.set_pupdr(pin, vals::Pupdr::PULL_DOWN));
                }
                gpio.moder()
                    .modify(|w| w.set_moder(pin, vals::Moder::ALTERNATE));
            }
        }
    });
}

struct Power<'a>(&'a RefCell<embassy_stm32::gpio::Output<'static>>);
impl gps::GpsPowerControl for Power<'_> {
    type Error = Infallible;
    fn set_enabled(&mut self, enabled: bool) -> Result<(), Infallible> {
        if enabled {
            if ASLEEP.swap(false, Relaxed) {
                self.0.borrow_mut().set_high();
                INITIALIZE_PENDING.store(true, Relaxed);
                WAKES.fetch_add(1, Relaxed);
                diagnostic_log(format_args!(
                    "GNSS power=on GPS_EN=high cold_start=true acquisition_s=300"
                ));
            }
        } else if !ASLEEP.swap(true, Relaxed) {
            GPS_TIME_FLAGS.store(0, Relaxed);
            PPS_TRUST.lock(|s| *s.borrow_mut() = PpsTrust::new());
            uart_pins_connected(false);
            self.0.borrow_mut().set_low();
            PROFILE_VALID.store(false, Relaxed);
            INITIALIZE_PENDING.store(false, Relaxed);
            SLEEPS.fetch_add(1, Relaxed);
            diagnostic_log(format_args!(
                "GNSS power=off GPS_EN=low uart_pins=high_z pulls=none; gps_time unavailable reason=power_off applied_leap_s=18"
            ));
        }
        Ok(())
    }
    fn set_reset_asserted(&mut self, _asserted: bool) -> Result<(), Infallible> {
        // L4 has no separately controlled receiver reset pin.
        Ok(())
    }
}
pub struct Pps {
    _chain: capture::Chain,
    // Captures start after boot; the compact optional microsecond value keeps
    // the added history within L4's SRAM budget.
    previous: Option<NonZeroU64>,
}
impl Pps {
    pub fn new(chain: capture::Chain) -> Self {
        Self {
            _chain: chain,
            previous: None,
        }
    }
}
impl gps::PpsSource for Pps {
    type Error = Infallible;
    async fn wait_for_pps(&mut self) -> Result<gps::PpsCapture, Infallible> {
        let edge = loop {
            let edge = capture::EDGES.receive().await;
            // Use the latched hardware timestamp, independent of UART time
            // validity, pairing and Time Service admission. Never throttle.
            pps_log(format_args!(
                "gps_pps edge={} mono_us={} capture_ticks={} delta_us={:?} irq_age_us={} gps_valid={:02x}",
                edge.sequence,
                edge.timestamp.as_micros(),
                edge.ticks,
                self.previous
                    .map(|p| edge.timestamp.as_micros().saturating_sub(p.get())),
                edge.age_us,
                GPS_TIME_FLAGS.load(Relaxed),
            ));
            if let Some(event) =
                PPS_TRUST.lock(|s| s.borrow_mut().observe_pps(edge.sequence, edge.timestamp))
            {
                diagnostic_log(format_args!(
                    "gps_pps_trust event={:?} edge={} mono_us={} window_s=15 tolerance_us=20",
                    event,
                    edge.sequence,
                    edge.timestamp.as_micros()
                ));
            }
            self.previous = NonZeroU64::new(edge.timestamp.as_micros());
            if edge.age_us < 10_000 {
                break edge;
            }
            streams::log(format_args!(
                "WARN GNSS stale PPS dropped age_us={}",
                edge.age_us
            ));
        };
        Ok(gps::PpsCapture {
            timing_source: gps::PpsTimingSource::ChainedTimerCapture,
            timestamp: edge.timestamp,
            capture_ticks: Some(edge.ticks),
            capture_frequency_hz: Some(1_000_000),
        })
    }
}

pub struct Serial {
    uart: BufferedUart<'static>,
    // Lives in the Embassy task state, not a stack-local message copy. Covers
    // 72-channel M10 NAV-SIG (1160-byte payload), plus framing headroom.
    framer: BoundedFramer<1200>,
    acquisition: Acquisition,
    timing: Timing,
    raw: [u8; 64],
    position: usize,
    length: usize,
    nmea: [u8; 128],
    nmea_pos: usize,
    nmea_len: usize,
    next_poll: Instant,
    fresh_fix: Option<Instant>,
    ack: bool,
    nak: bool,
    ram: bool,
    bbr: bool,
    receiver: Option<Receiver>,
    next_diagnostics: Instant,
    diagnostics_until: Instant,
    config_poll: usize,
    cyclic_fix: bool,
    cyclic_requested: bool,
    cyclic_active: bool,
    power_evidence: u8,
    next_power_request: Instant,
}
impl Serial {
    fn restore_uart(&mut self) -> Result<(), usart::Error> {
        let mut config = usart::Config::default();
        config.baudrate = 38400;
        config.eager_reads = Some(1);
        config.rx_pull = embassy_stm32::gpio::Pull::Down;
        self.uart
            .set_config(&config)
            .map_err(|_| usart::Error::Framing)?;
        uart_pins_connected(true);
        Ok(())
    }
    pub fn new(uart: BufferedUart<'static>) -> Self {
        Self {
            uart,
            framer: BoundedFramer::default(),
            acquisition: Acquisition::new(
                Instant::now().as_millis(),
                TIME.time_state().accepted_anchors,
            ),
            timing: Timing::new(),
            raw: [0; 64],
            position: 0,
            length: 0,
            nmea: [0; 128],
            nmea_pos: 0,
            nmea_len: 0,
            next_poll: Instant::now(),
            fresh_fix: None,
            ack: false,
            nak: false,
            ram: false,
            bbr: false,
            receiver: None,
            next_diagnostics: Instant::now(),
            diagnostics_until: Instant::now(),
            config_poll: 0,
            cyclic_fix: false,
            cyclic_requested: false,
            cyclic_active: false,
            power_evidence: 0,
            next_power_request: Instant::now(),
        }
    }
    async fn send(&mut self, bytes: &[u8]) -> Result<(), usart::Error> {
        if ASLEEP.load(Relaxed) {
            return Err(usart::Error::Framing);
        }
        with_timeout(Duration::from_secs(1), async {
            self.uart.write_all(bytes).await?;
            self.uart.flush().await
        })
        .await
        .unwrap_or(Err(usart::Error::Framing))
    }
    /// Run after every power-on; no receiver RAM, RTC or baud retention assumed.
    pub async fn initialize(&mut self, restart_navigation: bool) -> Result<Receiver, usart::Error> {
        self.reset_rx();
        self.receiver = None;
        self.cyclic_fix = false;
        self.cyclic_requested = false;
        self.cyclic_active = false;
        self.power_evidence = 0;
        self.next_power_request = Instant::now();
        self.timing = Timing::new();
        GPS_TIME_FLAGS.store(0, Relaxed);
        PPS_TRUST.lock(|s| *s.borrow_mut() = PpsTrust::new());
        self.ack = false;
        self.nak = false;
        self.ram = false;
        self.bbr = false;
        PROFILE_VALID.store(false, Relaxed);
        self.config_poll = 0;
        self.next_poll = Instant::now();
        self.next_diagnostics = Instant::now();
        self.diagnostics_until = Instant::now();
        self.acquisition = Acquisition::new(
            Instant::now().as_millis(),
            TIME.time_state().accepted_anchors,
        );
        // Only wake and identity polls precede detection. Two bounded sweeps
        // tolerate a receiver still booting during the first visit to its baud.
        let baseline = VERSIONS.load(Relaxed);
        let mut detected_baud = None;
        'scan: for sweep in 1..=2 {
            for baud in gnss_profile::BAUD_RATES {
                defmt::info!("AARDWOLF L4 GNSS scan sweep={} baud={}", sweep, baud);
                self.uart
                    .set_baudrate(baud)
                    .map_err(|_| usart::Error::Framing)?;
                self.reset_rx();
                self.send(&ublox::WAKE).await?;
                Timer::after_millis(500).await;
                self.next_poll = Instant::now();
                let deadline = Instant::now() + Duration::from_secs(2);
                while VERSIONS.load(Relaxed) == baseline && Instant::now() < deadline {
                    if Instant::now() >= self.next_poll {
                        self.send(&ublox::MON_VER).await?;
                        self.next_poll = Instant::now() + Duration::from_millis(500);
                    }
                    let _ = with_timeout(Duration::from_millis(100), self.pump()).await;
                }
                if VERSIONS.load(Relaxed) > baseline {
                    detected_baud = Some(baud);
                    break 'scan;
                }
            }
        }
        let Some(baud) = detected_baud else {
            return Err(usart::Error::Framing);
        };
        let Some(receiver) = self.receiver else {
            return Err(usart::Error::Framing);
        };
        DETECTED_BAUD.store(baud, Relaxed);
        defmt::info!(
            "AARDWOLF L4 GNSS DETECT receiver={} baud={}",
            receiver.name(),
            baud
        );
        // Change at the discovered baud, then verify at the operational baud.
        // A baud-change ACK can arrive at either rate; readback is the proof.
        self.send(if receiver == Receiver::M10 {
            &ublox::UART_PROFILE
        } else {
            &gnss_profile::LEGACY_UART
        })
        .await?;
        Timer::after_millis(100).await;
        self.uart
            .set_baudrate(38400)
            .map_err(|_| usart::Error::Framing)?;
        self.reset_rx();
        self.ram = false;
        self.bbr = false;
        if receiver != Receiver::M10 {
            self.until(2).await?;
            defmt::info!(
                "AARDWOLF L4 GNSS PROFILE PASS receiver={} baud=38400 CFG-PRT readback=true flash=false",
                receiver.name()
            );
        } else {
            for layer in [0, 1] {
                self.until(2 + layer).await?;
            }
            if !self.ram || !self.bbr || self.nak {
                return Err(usart::Error::Framing);
            }
            defmt::info!(
                "AARDWOLF L4 GNSS PROFILE PASS receiver=M10 baud=38400 ram=true bbr=true flash=false"
            );
        }
        PROFILE_VALID.store(true, Relaxed);
        if restart_navigation {
            self.send(&gnss_time::GNSS_RESET).await?;
            diagnostic_log(format_args!(
                "GNSS CFG-RST sent mode=02 navBbrMask=0000 navigation_data=preserved"
            ));
            Timer::after_millis(1000).await;
            self.reset_rx();
        }
        self.configure_timing().await?;
        {
            // Acquisition always starts in full power at 1 Hz, including after
            // GPS_EN wake and recovery, undoing any previous cyclic session.
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.power_evidence != 7 {
                if Instant::now() >= deadline {
                    return Err(usart::Error::Framing);
                }
                if Instant::now() >= self.next_power_request {
                    self.next_power_request = Instant::now() + Duration::from_secs(1);
                    self.send_power_profile(false).await?;
                }
                let _ = with_timeout(Duration::from_millis(200), self.pump()).await;
            }
            diagnostic_log(format_args!(
                "GNSS sleep_mode={:?} acquisition=FULL nav_hz=1 readback=true GPS_EN=high uart=enabled",
                GPS_SLEEP_MODE
            ));
        }
        if receiver == Receiver::M10 {
            // Clear a previous session's volatile event stream before polling.
            self.send(&SFRBX_OFF).await?;
        }
        self.acquisition = Acquisition::new(
            Instant::now().as_millis(),
            TIME.time_state().accepted_anchors,
        );
        diagnostic_log(format_args!(
            "GNSS DIAG enabled receiver={} span_rf_s=4 sat_sig_s=16 sfrbx_window_s=8 period_s=32",
            receiver.name()
        ));
        Ok(receiver)
    }
    fn gps_time_mode(&self) -> bool {
        matches!(self.receiver, Some(Receiver::M8 | Receiver::M10))
    }
    async fn send_power_profile(&mut self, cyclic: bool) -> Result<(), usart::Error> {
        if self.receiver == Some(Receiver::M10) {
            self.send(if cyclic {
                &gnss_power::M10_CYCLIC
            } else {
                &gnss_power::M10_FULL
            })
            .await?;
            self.send(&gnss_power::M10_POLL).await?;
        } else {
            if !cyclic {
                self.send(&gnss_power::LEGACY_FULL).await?;
            }
            self.send(if cyclic {
                &gnss_power::LEGACY_CYCLIC_RATE
            } else {
                &gnss_power::LEGACY_RATE
            })
            .await?;
            self.send(&gnss_power::LEGACY_PM).await?;
            self.send(if cyclic {
                &gnss_power::LEGACY_CYCLIC
            } else {
                &gnss_power::LEGACY_FULL
            })
            .await?;
            self.send(&gnss_power::LEGACY_RATE_POLL).await?;
            self.send(&gnss_power::LEGACY_PM_POLL).await?;
            self.send(&gnss_power::LEGACY_RXM_POLL).await?;
        }
        Ok(())
    }
    async fn cyclic_tick(&mut self) -> Result<(), usart::Error> {
        if GPS_SLEEP_MODE != GpsSleepMode::CYCLIC || !self.cyclic_fix || self.cyclic_active {
            return Ok(());
        }
        if !self.cyclic_requested {
            self.cyclic_requested = true;
            self.power_evidence = 0;
            self.next_power_request = Instant::now();
            diagnostic_log(format_args!(
                "GNSS PSMCT requested reason=valid_position nav_hz=0.1 pps_hz=1 pps=enabled GPS_EN=high uart=enabled"
            ));
        }
        if Instant::now() >= self.next_power_request {
            // State survives cancellable UART reads. Never claim PSMCT from an
            // ACK alone; retry if the complete power/rate readback is absent.
            self.next_power_request = Instant::now() + Duration::from_secs(5);
            self.send_power_profile(true).await?;
        }
        Ok(())
    }
    async fn configure_timing(&mut self) -> Result<(), usart::Error> {
        if !self.gps_time_mode() {
            return Ok(());
        }
        self.timing = Timing::new();
        if self.receiver == Some(Receiver::M8) {
            // Read existing delay calibration before changing the pulse grid.
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut request_at = Instant::now();
            while !self.timing.tp_read {
                if Instant::now() >= deadline {
                    return Err(usart::Error::Framing);
                }
                if Instant::now() >= request_at {
                    self.send(&gnss_time::TP5_POLL).await?;
                    request_at = Instant::now() + Duration::from_millis(500);
                }
                let _ = with_timeout(Duration::from_millis(500), self.pump()).await;
            }
            self.send(&gnss_time::m8_pulse_set(
                self.timing.delays,
                self.timing.pulse_enabled,
            ))
            .await?;
        } else {
            self.send(&gnss_time::m10_pulse_set(self.timing.pulse_enabled))
                .await?;
        }
        self.timing.pulse_verified = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut request_at = Instant::now();
        if self.receiver == Some(Receiver::M8) {
            self.send(&gnss_time::M8_TIME_OUTPUT).await?;
        }
        while !self.timing.pulse_verified || !self.timing.time_output_verified {
            if Instant::now() >= deadline {
                return Err(usart::Error::Framing);
            }
            if Instant::now() >= request_at {
                if self.receiver == Some(Receiver::M10) {
                    self.send(&gnss_time::m10_pulse_poll()).await?;
                } else {
                    self.send(&gnss_time::TP5_POLL).await?;
                    self.send(&gnss_time::M8_TIME_POLL).await?;
                }
                request_at = Instant::now() + Duration::from_millis(500);
            }
            let _ = with_timeout(Duration::from_millis(500), self.pump()).await;
        }
        diagnostic_log(format_args!(
            "GNSS GPS timing profile verified grid=GPS period_us=1000000 pulse_length_us=100000 raw_pps=locked_only anchor_gate=GPS_valid_07+15s applied_leap_s=18 position_required=false"
        ));
        Ok(())
    }
    fn reset_rx(&mut self) {
        self.framer.reset();
        self.position = 0;
        self.length = 0;
        self.fresh_fix = None;
        self.nmea_len = 0;
        self.nmea_pos = 0;
    }
    async fn until(&mut self, condition: u8) -> Result<(), usart::Error> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut next_request = Instant::now();
        loop {
            let done = match condition {
                2 => self.ram,
                _ => self.bbr,
            };
            if done {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(usart::Error::Framing);
            }
            if Instant::now() >= next_request {
                if self.receiver == Some(Receiver::M10) {
                    self.send(&ublox::uart_profile_poll(condition - 2)).await?;
                } else {
                    self.send(&gnss_profile::LEGACY_UART_POLL).await?;
                }
                next_request = Instant::now() + Duration::from_millis(500);
            }
            // Read keeps all framing state in self, including across cancellation.
            let _ = with_timeout(Duration::from_millis(200), self.pump()).await;
        }
    }
    async fn pump(&mut self) -> Result<(), usart::Error> {
        if ASLEEP.load(Relaxed) {
            return Err(usart::Error::Framing);
        }
        if self.position == self.length {
            match self.uart.read(&mut self.raw).await {
                Ok(n) => {
                    self.position = 0;
                    self.length = n;
                    RX_BYTES.fetch_add(n as u32, Relaxed);
                }
                Err(e) => {
                    UART_ERRORS.fetch_add(1, Relaxed);
                    self.framer.reset();
                    return Err(e);
                }
            }
        }
        while self.position < self.length {
            let b = self.raw[self.position];
            self.position += 1;
            if let Some(frame) = self.framer.push(b) {
                VALID_MESSAGES.fetch_add(1, Relaxed);
                if let Frame::Ubx { class, id, payload } = &frame {
                    {
                        if *class == 5
                            && *id == 0
                            && payload.len() == 2
                            && payload[0] == 6
                            && matches!(payload[1], 8 | 0x11 | 0x3b | 0x8a)
                        {
                            diagnostic_log(format_args!(
                                "WARN GNSS power profile NAK id={:02x} cyclic_requested={} readback_required=true",
                                payload[1], self.cyclic_requested
                            ));
                        }
                        if let Some(receiver) = self.receiver {
                            self.power_evidence |= gnss_power::evidence(
                                receiver,
                                self.cyclic_requested,
                                *class,
                                *id,
                                payload,
                            );
                            if self.cyclic_requested
                                && !self.cyclic_active
                                && self.power_evidence == 7
                            {
                                self.cyclic_active = true;
                                diagnostic_log(format_args!(
                                    "GNSS PSMCT verified receiver={} nav_hz=0.1 pps_hz=1 pps=enabled GPS_EN=high uart=enabled readback=true",
                                    receiver.name()
                                ));
                            }
                        }
                    }
                    if self.receiver == Some(Receiver::M10) {
                        self.acquisition.frame(
                            Instant::now().as_millis(),
                            *class,
                            *id,
                            payload,
                            diagnostic_log,
                        );
                    } else if self.acquisition.active && !ASLEEP.load(Relaxed) {
                        gnss_diagnostics::frame(*class, *id, payload);
                    }
                }
                match frame {
                    Frame::Ubx {
                        class: 0x0d,
                        id: 1,
                        payload,
                    } => {
                        if let Some(pulse) = gnss_time::TimePulse::parse(payload) {
                            pulse.log(diagnostic_log);
                        }
                    }
                    Frame::Ubx {
                        class: 6,
                        id: 1,
                        payload,
                    } if payload.len() == 8 && payload[..2] == [1, 0x20] => {
                        self.timing.time_output_verified = payload[3] == 1;
                    }
                    Frame::Nmea(bytes) => {
                        if self.acquisition.active
                            && Instant::now() < self.diagnostics_until
                            && bytes.len() >= 8
                            && (&bytes[3..6] == b"GSV" || &bytes[3..6] == b"GSA")
                        {
                            if let Ok(text) = core::str::from_utf8(&bytes[..bytes.len() - 2]) {
                                defmt::info!("GNSS DIAG NMEA {}", text);
                            }
                        }
                        // M8/M10 use validated binary GPS epochs and positions.
                        // Receiver NMEA UTC must not overwrite the fixed policy.
                        if !matches!(self.receiver, Some(Receiver::M8 | Receiver::M10))
                            && !ASLEEP.load(Relaxed)
                            && self
                                .fresh_fix
                                .is_some_and(|t| Instant::now() - t < Duration::from_secs(3))
                            && bytes.len() <= self.nmea.len()
                        {
                            self.nmea[..bytes.len()].copy_from_slice(bytes);
                            self.nmea_pos = 0;
                            self.nmea_len = bytes.len();
                            return Ok(());
                        }
                    }
                    Frame::Ubx {
                        class: 10,
                        id: 4,
                        payload,
                    } => {
                        if let Some(v) = ublox::version(payload) {
                            let receiver = Receiver::detect(payload);
                            if let Some(previous) = self.receiver {
                                if receiver != Some(previous) {
                                    RECOVER.store(true, Relaxed);
                                    return Err(usart::Error::Framing);
                                }
                            }
                            self.receiver = receiver;
                            VERSION.lock(|s| {
                                let mut text = s.borrow_mut();
                                text.clear();
                                let _ = write!(
                                    text,
                                    "{} sw={} hw={}",
                                    receiver.map_or("Unknown", Receiver::name),
                                    v.software,
                                    v.hardware
                                );
                            });
                            defmt::info!(
                                "AARDWOLF L4 GNSS version sw={} hw={}",
                                v.software,
                                v.hardware
                            );
                            for ext in v.extensions.chunks_exact(30) {
                                if let Some(s) = ublox::ascii_field(ext) {
                                    defmt::info!("AARDWOLF L4 GNSS extension {}", s);
                                }
                            }
                            VERSIONS.fetch_add(1, Relaxed);
                        }
                    }
                    Frame::Ubx {
                        class: 1,
                        id: 0x20,
                        payload,
                    } if matches!(self.receiver, Some(Receiver::M8 | Receiver::M10)) => {
                        if let Some(t) = GpsTime::parse(payload) {
                            let now = Instant::now();
                            self.timing.latest = Some(t);
                            GPS_TIME_FLAGS
                                .store(if t.valid_gps() { u32::from(t.valid) } else { 0 }, Relaxed);
                            if !ASLEEP.load(Relaxed) {
                                if let Some(event) =
                                    PPS_TRUST.lock(|s| s.borrow_mut().observe_time(t, now))
                                {
                                    diagnostic_log(format_args!(
                                        "gps_pps_trust event={:?} gps_valid={:02x} window_s=15 tolerance_us=20",
                                        event, t.valid
                                    ));
                                }
                                // Keep the epoch/count consistency check running while
                                // settling, but publish no UTC until raw PPS is trusted.
                                let joined = self.timing.pair(t, GPS.latest_pps(), now).filter(
                                    |(_, pps)| PPS_TRUST.lock(|s| s.borrow().allows(pps.timestamp)),
                                );
                                if let Some((second, pps)) = joined {
                                    GPS.publish_binary_time(
                                        gnss_time::utc_for_gps_second(second),
                                        now,
                                        pps,
                                        t.accuracy_ns,
                                    );
                                }
                                if now >= self.timing.next_log
                                    || (joined.is_some() && !self.timing.logged_join)
                                {
                                    self.timing.next_log = now + Duration::from_secs(30);
                                    diagnostic_log(format_args!(
                                        "gps_time week={} tow_ms={} ftow_ns={} valid={:02x} tacc_ns={} rx_leap_s={} applied_leap_s=18 source=fixed admitted={}",
                                        t.week, t.tow_ms, t.ftow_ns, t.valid, t.accuracy_ns, t.leap, joined.is_some()
                                    ));
                                    if let Some((second, pps)) = joined {
                                        self.timing.logged_join = true;
                                        diagnostic_log(format_args!(
                                            "gps_time_join gps_s={} utc_s={} pps={} capture_ticks={:?} rx_ticks={} grid=GPS",
                                            second,
                                            315964800 + second - 18,
                                            pps.pps_count,
                                            pps.capture_ticks,
                                            now.as_ticks()
                                        ));
                                    } else {
                                        diagnostic_log(format_args!(
                                            "gps_time_join matched=false pps={:?} rx_ticks={}",
                                            GPS.latest_pps().map(|p| p.pps_count),
                                            now.as_ticks()
                                        ));
                                    }
                                    if t.valid & 4 != 0 && t.leap != gnss_time::LEAP_SECONDS {
                                        diagnostic_log(format_args!(
                                            "WARN gps_utc_offset_mismatch receiver_s={} applied_s=18 policy=fixed gps_week={} tow_ms={}",
                                            t.leap, t.week, t.tow_ms
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    Frame::Ubx {
                        class: 0x13,
                        id: 0x60,
                        payload,
                    } if payload.len() == 8
                        && payload[1] == 0
                        && payload[3..8] == [0, 5, 0, 0, 0] =>
                    {
                        self.timing.aid_accepted = payload[0] == 1 && payload[2] == 0;
                        diagnostic_log(format_args!(
                            "GNSS MGA-GPS-UTC accepted={} info_code={} applied_leap_s=18",
                            self.timing.aid_accepted, payload[2]
                        ));
                    }
                    Frame::Ubx {
                        class: 6,
                        id: 0x31,
                        payload,
                    } if payload.len() == 32 && payload[0] == 0 => {
                        self.timing.delays[..4].copy_from_slice(&payload[4..8]);
                        self.timing.delays[4..].copy_from_slice(&payload[24..28]);
                        self.timing.tp_read = true;
                        if self.receiver == Some(Receiver::M8) {
                            self.timing.pulse_verified =
                                gnss_time::m8_pulse_matches(payload, self.timing.pulse_enabled);
                        }
                    }
                    Frame::Ubx {
                        class: 1,
                        id: 7,
                        payload,
                    } => {
                        if let Some(p) = self.receiver.and_then(|r| r.nav_pvt(payload)) {
                            if gnss_power::valid_position(&p) {
                                self.cyclic_fix = true;
                            }
                            if self.acquisition.active && Instant::now() < self.diagnostics_until {
                                defmt::info!(
                                    "GNSS DIAG PVT tow_ms={} fix={} satellites={} valid={:02x} flags={:02x} year={} month={} day={} hour={} minute={} second={} qualified={} pdop_centi={} horizontal_accuracy_mm={}",
                                    p.tow_ms,
                                    p.fix_type,
                                    p.satellites,
                                    p.valid,
                                    p.flags,
                                    p.year,
                                    p.month,
                                    p.day,
                                    p.hour,
                                    p.minute,
                                    p.second,
                                    p.qualified(),
                                    p.position_dop_centi,
                                    p.horizontal_accuracy_mm
                                );
                            }
                            if matches!(self.receiver, Some(Receiver::M8 | Receiver::M10)) {
                                // Location remains real and optional, independent of UTC resolution.
                                if gnss_power::valid_position(&p) {
                                    GPS.publish_binary_position(gps::GpsFix {
                                        latitude: gps::Coordinate {
                                            degrees_e7: p.latitude_e7,
                                        },
                                        longitude: gps::Coordinate {
                                            degrees_e7: p.longitude_e7,
                                        },
                                        utc_time: Default::default(),
                                        satellites: p.satellites,
                                        hdop_centi: None,
                                        system_timestamp: Instant::now(),
                                    });
                                    PVT_FIXES.fetch_add(1, Relaxed);
                                }
                            } else if p.qualified()
                                && u32::from_le_bytes(payload[12..16].try_into().unwrap())
                                    < GpsTime::MAX_ACCURACY_NS
                            {
                                self.fresh_fix = Some(Instant::now());
                                PVT_FIXES.fetch_add(1, Relaxed);
                            } else {
                                self.fresh_fix = None;
                            }
                        }
                    }
                    Frame::Ubx {
                        class: 6,
                        id: 0,
                        payload,
                    } if self.receiver != Some(Receiver::M10) => {
                        self.ram = gnss_profile::legacy_uart_matches(payload);
                    }
                    Frame::Ubx {
                        class: 5,
                        id,
                        payload,
                    } if payload == [6, 0x8a] => {
                        if id == 1 {
                            self.ack = true;
                        } else if id == 0 {
                            self.nak = true;
                        }
                    }
                    Frame::Ubx {
                        class: 6,
                        id: 0x8b,
                        payload,
                    } => {
                        if self.receiver == Some(Receiver::M10)
                            && gnss_time::m10_pulse_matches(payload, self.timing.pulse_enabled)
                        {
                            self.timing.pulse_verified = true;
                            self.timing.time_output_verified = true;
                        }
                        if ublox::uart_profile_matches(payload, 0) {
                            self.ram = true;
                        }
                        if ublox::uart_profile_matches(payload, 1) {
                            self.bbr = true;
                        }
                    }
                    _ => {}
                }
            }
            FRAME_ERRORS.store(self.framer.rejected, Relaxed);
        }
        Ok(())
    }

    async fn acquisition_tick(&mut self) -> Result<(), usart::Error> {
        if ASLEEP.load(Relaxed) {
            return Ok(());
        }
        let time = TIME.time_state();
        if self
            .acquisition
            .calibrated_anchor_received(time.accepted_anchors, time.frequency_calibration_locked)
        {
            self.acquisition.finish(diagnostic_log);
            self.diagnostics_until = Instant::now();
            diagnostic_log(format_args!(
                "GNSS DIAG disabled reason=calibrated PPS acquired"
            ));
        }
        if self.receiver == Some(Receiver::M10) {
            if let Some(command) = self
                .acquisition
                .poll(Instant::now().as_millis(), diagnostic_log)
            {
                self.send(command).await?;
            }
        }
        Ok(())
    }
}

fn diagnostic_log(args: core::fmt::Arguments<'_>) {
    streams::log(args);
    defmt::info!("{}", defmt::Display2Format(&args));
}

fn pps_log(args: core::fmt::Arguments<'_>) {
    // RTT retains the startup trace before the SD logger is available. Do not
    // fill the bounded syslog queue with pulses during slow SD startup.
    defmt::info!("{}", defmt::Display2Format(&args));
    if streams::LOG_OPEN.load(Relaxed) {
        streams::log(args);
    }
}
impl ErrorType for Serial {
    type Error = usart::Error;
}
impl Read for Serial {
    async fn read(&mut self, out: &mut [u8]) -> Result<usize, Self::Error> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            if ASLEEP.load(Relaxed) || INITIALIZE_PENDING.load(Relaxed) {
                if ASLEEP.load(Relaxed) && self.acquisition.active {
                    self.acquisition.finish(diagnostic_log);
                }
                self.reset_rx();
                Timer::after_millis(100).await;
                continue;
            }
            self.acquisition_tick().await?;
            self.cyclic_tick().await?;
            if self.gps_time_mode()
                && !ASLEEP.load(Relaxed)
                && (!self.timing.pulse_verified || !self.timing.time_output_verified)
                && Instant::now() >= self.timing.next_aid
            {
                self.timing.next_aid = Instant::now() + Duration::from_millis(500);
                if self.receiver == Some(Receiver::M10) {
                    if !self.timing.pulse_verified {
                        self.send(&gnss_time::m10_pulse_set(self.timing.pulse_enabled))
                            .await?;
                    }
                    self.send(&gnss_time::m10_pulse_poll()).await?;
                } else {
                    if !self.timing.pulse_verified {
                        self.send(&gnss_time::m8_pulse_set(
                            self.timing.delays,
                            self.timing.pulse_enabled,
                        ))
                        .await?;
                    }
                    self.send(&gnss_time::TP5_POLL).await?;
                    self.send(&gnss_time::M8_TIME_POLL).await?;
                }
            }
            if self.gps_time_mode()
                && !ASLEEP.load(Relaxed)
                && self.timing.pulse_verified
                && !self.timing.aid_accepted
                && self.timing.aid_attempts < 3
                && Instant::now() >= self.timing.next_aid
            {
                if let Some(packet) = self.timing.latest.and_then(GpsTime::aiding) {
                    self.timing.aid_attempts += 1;
                    self.timing.next_aid = Instant::now() + Duration::from_secs(2);
                    self.send(&packet).await?;
                    diagnostic_log(format_args!(
                        "GNSS MGA-GPS-UTC sent attempt={} applied_leap_s=18 A0=0 A1=0 week={} tow_ms={}",
                        self.timing.aid_attempts,
                        self.timing.latest.unwrap().week,
                        self.timing.latest.unwrap().tow_ms
                    ));
                }
            }
            if self.nmea_pos < self.nmea_len {
                let n = out.len().min(self.nmea_len - self.nmea_pos);
                out[..n].copy_from_slice(&self.nmea[self.nmea_pos..self.nmea_pos + n]);
                self.nmea_pos += n;
                return Ok(n);
            }
            if !ASLEEP.load(Relaxed) && Instant::now() >= self.next_poll {
                // NAV-TIMEGPS is streamed at the navigation epoch. Polling it
                // near PPS could return the preceding epoch and mislabel an edge.
                self.send(&ublox::NAV_PVT).await?;
                if self.gps_time_mode() {
                    // Diagnostic only: TIM-TP refers to the next pulse. Never
                    // use a polled response to label an earlier captured edge.
                    self.send(&gnss_time::TIM_TP_POLL).await?;
                }
                if self.receiver != Some(Receiver::M10)
                    && self.acquisition.active
                    && self.config_poll < gnss_diagnostics::CONFIG_POLLS.len()
                {
                    self.send(gnss_diagnostics::CONFIG_POLLS[self.config_poll])
                        .await?;
                    self.config_poll += 1;
                }
                if self.receiver != Some(Receiver::M10)
                    && self.acquisition.active
                    && Instant::now() >= self.next_diagnostics
                {
                    self.diagnostics_until = Instant::now() + Duration::from_secs(2);
                    self.next_diagnostics = Instant::now() + Duration::from_secs(30);
                    self.send(&gnss_diagnostics::STATUS).await?;
                    if self.receiver != Some(Receiver::M10) {
                        self.send(&gnss_diagnostics::SATELLITES).await?;
                        self.send(&gnss_diagnostics::HARDWARE).await?;
                        self.send(&gnss_diagnostics::DOP).await?;
                        if !self.gps_time_mode() {
                            self.send(&gnss_diagnostics::GPS_TIME).await?;
                        }
                        self.send(&gnss_diagnostics::UTC_TIME).await?;
                        self.send(&gnss_diagnostics::AIDING).await?;
                    }
                }
                self.next_poll = Instant::now()
                    + if self.cyclic_requested {
                        Duration::from_millis(u64::from(aardwolf::config::GPS_CYCLIC_NAV_PERIOD_MS))
                    } else {
                        Duration::from_secs(1)
                    };
            }
            // Periodically service the scheduler even if a receiver is silent.
            // Framing/partial reads live in self and survive cancellation.
            if let Ok(result) = with_timeout(Duration::from_millis(200), self.pump()).await {
                result?;
            }
        }
    }
}
impl Write for Serial {
    async fn write(&mut self, bytes: &[u8]) -> Result<usize, Self::Error> {
        self.send(bytes).await?;
        Ok(bytes.len())
    }
    async fn flush(&mut self) -> Result<(), Self::Error> {
        self.uart.flush().await
    }
}

#[embassy_executor::task]
pub async fn time_task() {
    raylar_time_service::TimeService::new(&TIME, Default::default())
        .run()
        .await;
}
#[embassy_executor::task]
pub async fn anchors_task() {
    raylar_time_service::gps::run_gps_time_source(
        GPS.time_receiver().unwrap().as_dyn(),
        TIME.anchor_sender(),
    )
    .await;
}
#[embassy_executor::task]
pub async fn location_task() {
    raylar_location_service::LocationService::<2, 9>::new(
        &LOCATION,
        GPS.fix_receiver().unwrap().as_dyn(),
        Default::default(),
    )
    .run()
    .await;
}
#[embassy_executor::task]
pub async fn driver_task(
    uart: BufferedUart<'static>,
    mut pps: Pps,
    enable: embassy_stm32::gpio::Output<'static>,
) {
    // Construct the large protocol state inside the task, then lend it to the
    // shared driver. Task arguments and nested futures retain only handles.
    let mut serial = Serial::new(uart);
    // Discovery can take tens of seconds. Drain/log PPS concurrently so the
    // initial phase trace does not depend on discovery or valid receiver time.
    // The same Pps instance retains its raw interval history afterwards.
    let receiver = match embassy_futures::select::select(serial.initialize(false), async {
        loop {
            let _ = gps::PpsSource::wait_for_pps(&mut pps).await;
        }
    })
    .await
    {
        embassy_futures::select::Either::First(result) => result.expect("initial GNSS profile"),
        embassy_futures::select::Either::Second(()) => unreachable!(),
    };
    diagnostic_log(format_args!(
        "GNSS sleep_mode={:?} hardware_duty_cycle={}",
        GPS_SLEEP_MODE,
        GPS_SLEEP_MODE == GpsSleepMode::HW
    ));
    let enable = RefCell::new(enable);
    // Inline the Copy configuration so a second 152-byte copy is not retained
    // in this task for the entire driver lifetime.
    gps::GpsDriver::new(
        &mut serial,
        pps,
        Power(&enable),
        &GPS,
        aardwolf::config::gps(receiver),
    )
    .run_with_recovery(Recovery { enable: &enable })
    .await;
}

struct Recovery<'a> {
    enable: &'a RefCell<embassy_stm32::gpio::Output<'static>>,
}
impl gps::GpsRecovery<&mut Serial> for Recovery<'_> {
    fn recover_on_errors(&self) -> bool {
        false
    }
    fn enabled(&self) -> bool {
        !ASLEEP.load(Relaxed)
    }
    fn initialization_pending(&self) -> bool {
        !ASLEEP.load(Relaxed) && INITIALIZE_PENDING.load(Relaxed)
    }
    async fn initialize_transport(&mut self, serial: &mut &mut Serial) -> bool {
        crate::gnss_recovery::clear(&mut serial.uart).await;
        Timer::after_millis(3000).await;
        if ASLEEP.load(Relaxed) {
            return false;
        }
        if serial.restore_uart().is_err() {
            return false;
        }
        diagnostic_log(format_args!(
            "GNSS UART restored after power-on delay tx=PA2 rx=PA3 baud=38400"
        ));
        let success = serial.initialize(true).await.is_ok();
        if success {
            INITIALIZE_PENDING.store(false, Relaxed);
            RECOVER.store(false, Relaxed);
        }
        success
    }
    fn valid_messages(&self) -> u32 {
        VALID_MESSAGES.load(Relaxed)
    }
    fn hardware_errors(&self) -> u32 {
        crate::gnss_recovery::ERRORS.load(Relaxed)
    }
    fn requested(&self) -> bool {
        RECOVER.load(Relaxed)
    }
    fn report(&mut self, message: &'static str) {
        defmt::warn!("{}", message);
        crate::incidents::log(
            raylar_logging_service::LogLevel::Warn,
            format_args!(
                "{} hw_errors={} pps={}",
                message,
                crate::gnss_recovery::ERRORS.load(Relaxed),
                GPS.stats().num_pps_events
            ),
        );
    }
    async fn recover(&mut self, serial: &mut &mut Serial) -> bool {
        GPS_TIME_FLAGS.store(0, Relaxed);
        RECOVERING.store(true, Relaxed);
        let _guard = RecoveryGuard;
        RECOVER.store(false, Relaxed);
        PROFILE_VALID.store(false, Relaxed);
        uart_pins_connected(false);
        self.enable.borrow_mut().set_low();
        Timer::after_millis(500).await;
        // A manager timeout can power off while recovery is awaiting the UART.
        if ASLEEP.load(Relaxed) {
            return false;
        }
        self.enable.borrow_mut().set_high();
        INITIALIZE_PENDING.store(true, Relaxed);
        let success = self.initialize_transport(serial).await;
        serial.reset_rx();
        if !success && !ASLEEP.load(Relaxed) {
            RECOVER.store(true, Relaxed);
        }
        success
    }
}

/// Same calibration/phase feedback contract as U5 common time composition.
#[embassy_executor::task]
pub async fn quality_task() {
    use gps::{GpsCommand, OperatingState};
    let mut watch = TIME.state_receiver().unwrap();
    let mut locked = false;
    let mut observed_accepted = 0;
    let mut observed_rejected = 0;
    loop {
        let state = watch.changed().await;
        if state.frequency_calibration_locked && !locked {
            GPS.command_sender()
                .send(GpsCommand::FrequencyCalibrationLocked)
                .await;
            locked = true;
            defmt::info!(
                "AARDWOLF L4 CALIBRATION LOCK samples={} correction_ppb={}",
                state.frequency_calibration_samples,
                state.calibrated_frequency_error_ppb
            );
        }
        let accepted = state.accepted_anchors != observed_accepted;
        let rejected = state.rejected_anchors != observed_rejected;
        let observation = u64::from(state.accepted_anchors) + u64::from(state.rejected_anchors);
        if locked
            && (accepted || rejected)
            && GPS.stats().operating_state == OperatingState::Acquired
        {
            GPS.command_sender()
                .send(GpsCommand::PhaseQuality {
                    observation_sequence: observation,
                    accepted: accepted && !rejected,
                    residual_us: state.last_anchor_residual_us,
                    uncertainty_us: state.uncertainty_us,
                    pps_gate_active: state.pps_reacquisition_active,
                })
                .await;
        }
        observed_accepted = state.accepted_anchors;
        observed_rejected = state.rejected_anchors;
    }
}

/// Observe physical silence and resumed anchors; manager state alone is not proof.
pub struct CycleCheck {
    recovery_epoch: u32,
    previous_sleep: bool,
    since: Instant,
    quiet: Option<((u32, u32), Instant)>,
    slept: bool,
    quiet_sleeps: u32,
    sleep_versions: u32,
    anchors_at_wake: u32,
    pub verified: bool,
}
impl CycleCheck {
    pub fn new() -> Self {
        Self {
            recovery_epoch: RECOVERY_EPOCH.load(Relaxed),
            previous_sleep: false,
            since: Instant::now(),
            quiet: None,
            slept: false,
            quiet_sleeps: 0,
            sleep_versions: 0,
            anchors_at_wake: 0,
            verified: false,
        }
    }
    pub fn update(&mut self) {
        let epoch = RECOVERY_EPOCH.load(Relaxed);
        if RECOVERING.load(Relaxed) || epoch != self.recovery_epoch {
            // Recovery intentionally power-cycles/polls the receiver. Restart
            // the quiet interval after it completes (or is cancelled).
            self.recovery_epoch = epoch;
            self.since = Instant::now();
            self.quiet = None;
            return;
        }
        let sleeping = ASLEEP.load(Relaxed);
        if sleeping != self.previous_sleep {
            self.since = Instant::now();
            self.quiet = None;
            if sleeping {
                self.sleep_versions = VERSIONS.load(Relaxed);
            }
            if !sleeping && self.slept {
                self.anchors_at_wake = TIME.time_state().accepted_anchors;
            }
            self.previous_sleep = sleeping;
        }
        let age = Instant::now() - self.since;
        let counters = (RX_BYTES.load(Relaxed), capture::IRQS.load(Relaxed));
        if sleeping && age >= Duration::from_secs(3) {
            if let Some((previous, quiet_since)) = self.quiet {
                if previous != counters {
                    streams::log(format_args!(
                        "WARN GNSS power-off activity uart_delta={} pps_delta={} calibrated={}",
                        counters.0.wrapping_sub(previous.0),
                        counters.1.wrapping_sub(previous.1),
                        GPS.stats().initial_calibration_complete
                    ));
                    self.quiet = Some((counters, Instant::now()));
                    return;
                }
                let sleeps = SLEEPS.load(Relaxed);
                if Instant::now() - quiet_since >= Duration::from_secs(7)
                    && self.quiet_sleeps != sleeps
                {
                    self.slept = true;
                    self.quiet_sleeps = sleeps;
                    streams::log(format_args!(
                        "gps_power_off_verified uart_quiet=true pps_quiet=true GPS_EN=low"
                    ));
                    defmt::info!("AARDWOLF L4 GNSS POWER OFF PASS uart_quiet=true pps_quiet=true");
                    if cfg!(feature = "bench-gps-cycle")
                        && self.verified
                        && GPS.stats().num_phase_qualified_shutdowns > 0
                    {
                        BENCH_FINISH.store(true, Relaxed);
                    }
                }
            } else {
                self.quiet = Some((counters, Instant::now()));
            }
        }
        let time = TIME.time_state();
        if !sleeping
            && self.slept
            && !self.verified
            && time.accepted_anchors >= self.anchors_at_wake + 20
            && !time.pps_reacquisition_active
            && GPS.stats().num_reacquisition_successes > 0
            && VERSIONS.load(Relaxed) > self.sleep_versions
        {
            self.verified = true;
            streams::log(format_args!(
                "gps_wake_verified fixes={} accepted={} calibrated_ppb={} cold_start=true",
                GPS.stats().num_reacquisition_successes,
                time.accepted_anchors,
                time.calibrated_frequency_error_ppb
            ));
            defmt::info!(
                "AARDWOLF L4 GNSS WAKE PASS elapsed_ms={} accepted_since_wake={} reacquired={} correction_ppb={}",
                age.as_millis(),
                time.accepted_anchors - self.anchors_at_wake,
                GPS.stats().num_reacquisition_successes,
                time.calibrated_frequency_error_ppb
            );
        }
    }
}
