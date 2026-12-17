//! L4 M8/M10 GPS time policy. GPS seconds are primary; UTC = GPS - 18 s.
//! See docs/gnss-gps-time-20261211.md for the deliberate fixed-offset policy.
use embassy_time::{Duration, Instant};
use raylar_drivers::gps::{ublox, PpsInfo, UtcDate, UtcDateTime, UtcTime};

pub const LEAP_SECONDS: i8 = 18;
pub const PPS_SETTLE_INTERVALS: u8 = 15;
// Match the Time Service's 20 ppm cadence gate. Exact microsecond equality
// would reject normal L4 oscillator error (about -9 to -15 ppm in trials).
pub const PPS_CADENCE_TOLERANCE_US: u64 = 20;

#[derive(Debug, PartialEq, Eq)]
pub enum PpsTrustEvent {
    Started,
    LostValidity,
    Reset,
    Qualified,
}

/// L4-only admission, driven by every raw capture rather than UART cadence.
pub struct PpsTrust {
    valid_since: Option<Instant>,
    previous: Option<(u64, Instant)>,
    clean_intervals: u8,
}

impl PpsTrust {
    pub const fn new() -> Self {
        Self {
            valid_since: None,
            previous: None,
            clean_intervals: 0,
        }
    }

    pub fn observe_time(&mut self, time: GpsTime, received: Instant) -> Option<PpsTrustEvent> {
        let valid = time.valid & 7 == 7 && time.valid_gps();
        match (self.valid_since.is_some(), valid) {
            (false, true) => {
                self.valid_since = Some(received);
                self.previous = None;
                self.clean_intervals = 0;
                Some(PpsTrustEvent::Started)
            }
            (true, false) => {
                *self = Self::new();
                Some(PpsTrustEvent::LostValidity)
            }
            _ => None,
        }
    }

    pub fn observe_pps(&mut self, sequence: u64, timestamp: Instant) -> Option<PpsTrustEvent> {
        let since = self.valid_since?;
        // A queued capture predating valid=07 cannot contribute to the window.
        if timestamp < since {
            return None;
        }
        let previous = self.previous.replace((sequence, timestamp));
        let Some((last_sequence, last_time)) = previous else {
            return None;
        };
        let clean = sequence.checked_sub(last_sequence) == Some(1)
            && timestamp > last_time
            && (timestamp - last_time).as_micros().abs_diff(1_000_000) <= PPS_CADENCE_TOLERANCE_US;
        if !clean {
            self.clean_intervals = 0;
            return Some(PpsTrustEvent::Reset);
        }
        // Fifteen completed nominal seconds remain untrusted. Only the next
        // clean edge may be labelled as the first anchor.
        if self.clean_intervals <= PPS_SETTLE_INTERVALS {
            self.clean_intervals += 1;
            if self.clean_intervals > PPS_SETTLE_INTERVALS {
                return Some(PpsTrustEvent::Qualified);
            }
        }
        None
    }

    pub fn allows(&self, timestamp: Instant) -> bool {
        self.valid_since.is_some()
            && self.clean_intervals > PPS_SETTLE_INTERVALS
            && self.previous.is_some_and(|(_, last)| last == timestamp)
    }
}
// GNSS-only controlled reset, navBbrMask=0: clear no navigation data.
pub const GNSS_RESET: [u8; 12] = ublox::packet(6, 4, &[0, 0, 2, 0]);
pub const M8_TIME_OUTPUT: [u8; 16] = ublox::packet(6, 1, &[1, 0x20, 0, 1, 0, 0, 0, 0]);
pub const M8_TIME_POLL: [u8; 10] = ublox::packet(6, 1, &[1, 0x20]);
pub const TP5_POLL: [u8; 9] = ublox::packet(6, 0x31, &[0]);
pub const TIM_TP_POLL: [u8; 8] = ublox::packet(0x0d, 1, &[]);

/// UBX-TIM-TP describes the next pulse, not the preceding captured edge.
/// M10 SPG 5.10 interface description, UBX-21035062 R03, section 3.18.2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimePulse {
    pub tow_ms: u32,
    pub sub_ms: u32,
    pub qerr_ps: i32,
    pub week: u16,
    pub flags: u8,
    pub reference: u8,
}
impl TimePulse {
    pub fn parse(p: &[u8]) -> Option<Self> {
        if p.len() != 16 {
            return None;
        }
        Some(Self {
            tow_ms: u32_at(p, 0),
            sub_ms: u32_at(p, 4),
            qerr_ps: u32_at(p, 8) as i32,
            week: u16::from_le_bytes([p[12], p[13]]),
            flags: p[14],
            reference: p[15],
        })
    }

    pub fn log(self, emit: impl FnOnce(core::fmt::Arguments<'_>)) {
        emit(format_args!(
            "gps_tim_tp week={} tow_ms={} sub_ms={} qerr_ps={} flags={:02x} ref={:02x} next_locked={} qerr_valid={}",
            self.week, self.tow_ms, self.sub_ms, self.qerr_ps, self.flags, self.reference,
            self.flags & 0x20 == 0, self.flags & 0x10 == 0,
        ));
    }
}

// RAM only. Period in microseconds, pulse length in microseconds, GPS grid.
// Suppress unlocked PPS; select the 100 ms locked pulse once GNSS time is valid.
// Host anchor admission still waits for valid=07 and raw-capture settling.
const TP_KEYS: [(u32, u32); 14] = [
    (0x20050023, 0),
    (0x20050030, 1),
    (0x40050002, 1_000_000),
    (0x40050003, 1_000_000),
    (0x40050004, 0), // LEN_TP1: no unlocked pulse.
    (0x40050005, 100_000),
    (0x10050007, 1),
    (0x10050008, 1),
    (0x10050009, 1), // USE_LOCKED_TP1.
    (0x1005000a, 1),
    (0x1005000b, 1),
    (0x2005000c, 1),
    (0x10110025, 1), // ACKAIDING, so MGA acceptance is observable.
    (0x20910048, 1), // NAV-TIMEGPS UART1 each epoch, never a stale polled epoch.
];
pub fn m10_pulse_set(enabled: bool) -> [u8; 94] {
    let mut p = [0; 86];
    p[1] = 1;
    let mut at = 4;
    for (key, value) in TP_KEYS {
        p[at..at + 4].copy_from_slice(&key.to_le_bytes());
        at += 4;
        let n = if key >> 28 == 4 { 4 } else { 1 };
        let value = if key == 0x10050007 {
            u32::from(enabled)
        } else {
            value
        };
        p[at..at + n].copy_from_slice(&value.to_le_bytes()[..n]);
        at += n;
    }
    assert_eq!(at, p.len());
    ublox::packet(6, 0x8a, &p)
}
pub fn m10_pulse_poll() -> [u8; 68] {
    let mut p = [0; 60];
    for (i, (key, _)) in TP_KEYS.iter().enumerate() {
        p[4 + i * 4..8 + i * 4].copy_from_slice(&key.to_le_bytes());
    }
    ublox::packet(6, 0x8b, &p)
}
pub fn m10_pulse_matches(p: &[u8], enabled: bool) -> bool {
    if p.len() != 86 || p[..4] != [1, 0, 0, 0] {
        return false;
    }
    let (mut at, mut seen) = (4, 0u16);
    while at + 4 <= p.len() {
        let key = u32_at(p, at);
        at += 4;
        let Some(i) = TP_KEYS.iter().position(|(k, _)| *k == key) else {
            return false;
        };
        let n = if key >> 28 == 4 { 4 } else { 1 };
        if seen & (1 << i) != 0
            || p.get(at..at + n)
                != Some(
                    &(if key == 0x10050007 {
                        u32::from(enabled)
                    } else {
                        TP_KEYS[i].1
                    })
                    .to_le_bytes()[..n],
                )
        {
            return false;
        }
        seen |= 1 << i;
        at += n;
    }
    at == p.len() && seen == 0x3fff
}
pub fn m8_pulse_set(delays: [u8; 8], enabled: bool) -> [u8; 40] {
    let mut p = [0; 32];
    p[1] = 1;
    p[4..8].copy_from_slice(&delays[..4]);
    p[8..12].copy_from_slice(&1_000_000u32.to_le_bytes());
    p[12..16].copy_from_slice(&1_000_000u32.to_le_bytes());
    p[16..20].copy_from_slice(&0u32.to_le_bytes());
    p[20..24].copy_from_slice(&100_000u32.to_le_bytes());
    p[24..28].copy_from_slice(&delays[4..]);
    p[28..32].copy_from_slice(&(0xf6u32 | u32::from(enabled)).to_le_bytes());
    ublox::packet(6, 0x31, &p)
}
pub fn m8_pulse_matches(p: &[u8], enabled: bool) -> bool {
    p.len() == 32
        && p[0] == 0
        && u32_at(p, 8) == 1_000_000
        && u32_at(p, 12) == 1_000_000
        && u32_at(p, 16) == 0
        && u32_at(p, 20) == 100_000
        && u32_at(p, 28) & 0x7ff == (0xf6 | u32::from(enabled))
}

#[derive(Clone, Copy, Debug)]
pub struct GpsTime {
    pub tow_ms: u32,
    pub ftow_ns: i32,
    pub week: i16,
    pub leap: i8,
    pub valid: u8,
    pub accuracy_ns: u32,
}
fn u32_at(p: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(p[at..at + 4].try_into().unwrap())
}
impl GpsTime {
    /// L4 rejects the receiver's unreliable ~20 ms acquisition epochs.
    pub const MAX_ACCURACY_NS: u32 = 10_000_000;

    pub fn parse(p: &[u8]) -> Option<Self> {
        if p.len() != 16 {
            return None;
        }
        Some(Self {
            tow_ms: u32_at(p, 0),
            ftow_ns: u32_at(p, 4) as i32,
            week: i16::from_le_bytes([p[8], p[9]]),
            leap: p[10] as i8,
            valid: p[11],
            accuracy_ns: u32_at(p, 12),
        })
    }
    pub fn valid_gps(self) -> bool {
        self.valid & 3 == 3
            && self.accuracy_ns < Self::MAX_ACCURACY_NS
            && self.week >= 0
            && self.tow_ms < 604_800_000
            && (-500_000..=500_000).contains(&self.ftow_ns)
    }
    /// Nearest GPS second, only if the NAV epoch is within 2 ms of its edge.
    /// Supports signed fTOW and carry across week boundaries.
    pub fn edge_seconds(self) -> Option<i64> {
        // Accuracy admission also gates aiding, before any epoch labels a PPS.
        if !self.valid_gps() {
            return None;
        }
        let ns = i64::from(self.tow_ms) * 1_000_000 + i64::from(self.ftow_ns);
        let second = (ns + 500_000_000).div_euclid(1_000_000_000);
        if (ns - second * 1_000_000_000).abs() > 2_000_000 {
            return None;
        }
        Some(i64::from(self.week) * 604_800 + second)
    }
    pub fn aiding(self) -> Option<[u8; 28]> {
        if !self.valid_gps() {
            return None;
        }
        let mut p = [0; 20];
        p[0] = 5;
        p[12] = LEAP_SECONDS as u8;
        p[13] = (self.tow_ms / 1000 / 4096) as u8;
        p[14] = self.week as u8;
        p[15] = self.week as u8;
        p[16] = 7;
        p[17] = LEAP_SECONDS as u8;
        // A0=A1=0 is our explicit integer-offset approximation. Equal current
        // and future leap offsets encode no leap step.
        Some(ublox::packet(0x13, 0, &p))
    }
}

pub fn utc_for_gps_second(gps: i64) -> UtcDateTime {
    let unix = 315_964_800 + gps - i64::from(LEAP_SECONDS);
    let day = unix.div_euclid(86400);
    let tod = unix.rem_euclid(86400);
    let z = day + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    UtcDateTime {
        date: Some(UtcDate {
            year: year as u16,
            month: month as u8,
            day: d as u8,
        }),
        time: UtcTime {
            hour: (tod / 3600) as u8,
            minute: (tod / 60 % 60) as u8,
            second: (tod % 60) as u8,
        },
    }
}

pub struct Timing {
    pub pulse_verified: bool,
    pub pulse_enabled: bool,
    pub time_output_verified: bool,
    pub tp_read: bool,
    pub delays: [u8; 8],
    pub latest: Option<GpsTime>,
    last_second: Option<i64>,
    last_pps: u64,
    pub aid_attempts: u8,
    pub aid_accepted: bool,
    pub next_aid: Instant,
    pub next_log: Instant,
    pub logged_join: bool,
}
impl Timing {
    pub fn new() -> Self {
        Self {
            pulse_verified: false,
            // Acquisition pulses remain observable before receiver time is valid.
            // pair() independently validates GPS time before labelling an edge.
            pulse_enabled: true,
            time_output_verified: false,
            tp_read: false,
            delays: [0; 8],
            latest: None,
            last_second: None,
            last_pps: 0,
            aid_attempts: 0,
            aid_accepted: false,
            next_aid: Instant::now(),
            next_log: Instant::now(),
            logged_join: false,
        }
    }
    pub fn pair(
        &mut self,
        time: GpsTime,
        pps: Option<PpsInfo>,
        received: Instant,
    ) -> Option<(i64, PpsInfo)> {
        if !self.pulse_enabled || !self.pulse_verified || !self.time_output_verified {
            return None;
        }
        let second = time.edge_seconds()?;
        let pps = pps?;
        if pps.timestamp > received
            || received - pps.timestamp > Duration::from_millis(750)
            || pps.pps_count <= self.last_pps
            || self.last_second.is_some_and(|s| second <= s)
        {
            return None;
        }
        // Once acquired, require matching GPS and hardware-PPS advances. This
        // rejects stale/repeated epoch responses and one-second slips.
        let consistent = self
            .last_second
            .is_some_and(|last| second - last == (pps.pps_count - self.last_pps) as i64);
        self.last_second = Some(second);
        self.last_pps = pps.pps_count;
        consistent.then_some((second, pps))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use raylar_drivers::gps::{GpsResources, PpsTimingSource};

    fn time() -> GpsTime {
        GpsTime {
            tow_ms: 18000,
            ftow_ns: 0,
            week: 1930,
            leap: 0,
            valid: 3,
            accuracy_ns: 500,
        }
    }
    fn edge(count: u64, us: u64) -> PpsInfo {
        PpsInfo {
            pps_count: count,
            timestamp: Instant::from_micros(us),
            capture_ticks: Some(us),
            capture_delta_ticks: Some(1_000_000),
            capture_frequency_hz: Some(1_000_000),
            delta_time: Some(Duration::from_secs(1)),
            timing_source: PpsTimingSource::ChainedTimerCapture,
        }
    }
    fn ready() -> Timing {
        let mut s = Timing::new();
        s.pulse_verified = true;
        s.pulse_enabled = true;
        s.time_output_verified = true;
        s
    }
    fn checksum(p: &[u8]) {
        assert_eq!(
            ublox::ubx_checksum(&p[2..p.len() - 2]),
            (p[p.len() - 2], p[p.len() - 1])
        );
    }

    #[test]
    fn pps_trust_requires_07_then_fifteen_intervals_and_the_next_edge() {
        let mut trust = PpsTrust::new();
        let mut t = time();
        assert_eq!(trust.observe_time(t, Instant::from_micros(0)), None);
        for seq in 1..=20 {
            let at = Instant::from_micros(seq * 1_000_000);
            trust.observe_pps(seq, at);
            assert!(!trust.allows(at));
        }
        t.valid = 7;
        assert_eq!(
            trust.observe_time(t, Instant::from_micros(20_100_000)),
            Some(PpsTrustEvent::Started)
        );
        // A delayed capture from before valid=07 is not a baseline.
        trust.observe_pps(20, Instant::from_micros(20_000_000));
        for i in 0..=16 {
            let at = Instant::from_micros(21_000_000 + i * 999_985);
            let event = trust.observe_pps(21 + i, at);
            assert_eq!(trust.allows(at), i == 16);
            assert_eq!(event, (i == 16).then_some(PpsTrustEvent::Qualified));
        }
    }

    #[test]
    fn observed_l4_phase_transitions_restart_window_before_any_time_anchor() {
        // Actual phase-transition captures from the two L4 trials. Treat the
        // last pre-transition capture as a near-complete settling window.
        for trace in [
            [235_127_860, 236_127_854, 236_504_851, 237_468_788],
            [31_129_362, 32_129_349, 32_999_337, 33_963_007],
        ] {
            let mut t = time();
            t.valid = 7;
            let mut trust = PpsTrust::new();
            trust.observe_time(t, Instant::from_micros(trace[0] - 14_000_001));
            for i in 0..14 {
                trust.observe_pps(i + 1, Instant::from_micros(trace[0] - (13 - i) * 1_000_000));
            }
            assert!(!trust.allows(Instant::from_micros(trace[0])));
            assert_eq!(trust.observe_pps(15, Instant::from_micros(trace[1])), None);
            for (sequence, us) in [(16, trace[2]), (17, trace[3])] {
                assert_eq!(
                    trust.observe_pps(sequence, Instant::from_micros(us)),
                    Some(PpsTrustEvent::Reset)
                );
                assert!(!trust.allows(Instant::from_micros(us)));
            }

            let resources = GpsResources::<128, 2, 8, 1>::new();
            let mut estimator = raylar_time_service::TimeEstimator::new(Default::default());
            let mut timing = ready();
            // Exercise real pairing/publication/anchor conversion. Neither
            // the GPS manager nor the Time Service sees untrusted time.
            for i in 0..=16 {
                let us = trace[3] + i * 999_985;
                let at = Instant::from_micros(us);
                if i != 0 {
                    trust.observe_pps(17 + i, at);
                }
                t.tow_ms = 18_000 + i as u32 * 1000;
                let joined = timing
                    .pair(t, Some(edge(17 + i, us)), at + Duration::from_millis(200))
                    .filter(|(_, p)| trust.allows(p.timestamp));
                if let Some((second, pps)) = joined {
                    resources.publish_binary_time(
                        utc_for_gps_second(second),
                        at + Duration::from_millis(200),
                        pps,
                        t.accuracy_ns,
                    );
                    let anchor = raylar_time_service::gps::correlation_to_anchor(
                        resources.latest_time_correlation().unwrap(),
                    )
                    .unwrap();
                    assert!(estimator.ingest(anchor));
                    assert_eq!(i, 16);
                    assert_eq!(anchor.system_time, at);
                }
                assert_eq!(resources.stats().got_first_fix, i == 16);
                assert_eq!(estimator.state().accepted_anchors, u32::from(i == 16));
                assert_eq!(
                    estimator.state().frequency_calibration_samples,
                    u8::from(i == 16)
                );
            }
        }
    }

    #[test]
    fn every_raw_edge_resets_even_with_no_intervening_uart_observation() {
        let mut t = time();
        t.valid = 7;
        let mut trust = PpsTrust::new();
        trust.observe_time(t, Instant::from_micros(0));
        for i in 1..=17 {
            trust.observe_pps(i, Instant::from_micros(i * 1_000_000));
        }
        assert!(trust.allows(Instant::from_micros(17_000_000)));
        // Extra pulse between otherwise regular epochs must revoke trust.
        assert_eq!(
            trust.observe_pps(18, Instant::from_micros(17_500_000)),
            Some(PpsTrustEvent::Reset)
        );
        assert_eq!(
            trust.observe_pps(19, Instant::from_micros(18_000_000)),
            Some(PpsTrustEvent::Reset)
        );
        assert!(!trust.allows(Instant::from_micros(18_000_000)));
        for i in 1..=16 {
            let at = Instant::from_micros(18_000_000 + i * 1_000_000);
            trust.observe_pps(19 + i, at);
            assert_eq!(trust.allows(at), i == 16);
        }
        // A missed capture is also an interrupted window.
        assert_eq!(
            trust.observe_pps(37, Instant::from_micros(36_000_000)),
            Some(PpsTrustEvent::Reset)
        );
        assert!(!trust.allows(Instant::from_micros(36_000_000)));
    }

    #[test]
    fn pps_trust_cadence_tolerance_is_inclusive_and_validity_loss_restarts() {
        let mut t = time();
        t.valid = 7;
        for delta in [999_979, 999_980, 1_000_020, 1_000_021] {
            let mut trust = PpsTrust::new();
            trust.observe_time(t, Instant::from_micros(0));
            trust.observe_pps(1, Instant::from_micros(1_000_000));
            let clean = (999_980..=1_000_020).contains(&delta);
            assert_eq!(
                trust.observe_pps(2, Instant::from_micros(1_000_000 + delta)),
                (!clean).then_some(PpsTrustEvent::Reset)
            );
        }
        for invalid in [
            GpsTime { valid: 3, ..t },
            GpsTime {
                accuracy_ns: 10_000_000,
                ..t
            },
        ] {
            let mut trust = PpsTrust::new();
            trust.observe_time(t, Instant::from_micros(0));
            for i in 1..=17 {
                trust.observe_pps(i, Instant::from_micros(i * 1_000_000));
            }
            assert!(trust.allows(Instant::from_micros(17_000_000)));
            assert_eq!(
                trust.observe_time(invalid, Instant::from_micros(17_100_000)),
                Some(PpsTrustEvent::LostValidity)
            );
            assert!(!trust.allows(Instant::from_micros(17_000_000)));
            assert_eq!(
                trust.observe_time(t, Instant::from_micros(18_100_000)),
                Some(PpsTrustEvent::Started)
            );
            for i in 0..=16 {
                let at = Instant::from_micros((19 + i) * 1_000_000);
                trust.observe_pps(19 + i, at);
                assert_eq!(trust.allows(at), i == 16);
            }
        }
    }

    #[test]
    fn acquisition_pulses_cannot_label_invalid_gps_time() {
        assert!(Timing::new().pulse_enabled);
        let mut s = ready();
        let mut t = time();
        for (i, valid) in [0, 1, 2, 4, 5, 6].into_iter().enumerate() {
            t.valid = valid;
            let count = i as u64 + 1;
            assert!(s
                .pair(
                    t,
                    Some(edge(count, count * 1_000_000)),
                    Instant::from_micros(count * 1_000_000 + 100_000),
                )
                .is_none());
        }
        t.valid = 3;
        // Invalid epochs must not seed the consecutive GPS/PPS check.
        assert!(s
            .pair(t, Some(edge(7, 7_000_000)), Instant::from_micros(7_100_000))
            .is_none());
        t.tow_ms += 1000;
        assert!(s
            .pair(t, Some(edge(8, 8_000_000)), Instant::from_micros(8_100_000))
            .is_some());
    }

    #[test]
    fn gps_without_utc_or_position_is_sufficient_but_week_is_required() {
        let t = time();
        assert_eq!(t.valid & 4, 0);
        assert!(t.valid_gps());
        assert!(t.edge_seconds().is_some());
        assert!(t.aiding().is_some());
        for valid in [0, 1, 2, 4, 5, 6] {
            let mut t = t;
            t.valid = valid;
            assert!(t.edge_seconds().is_none());
            assert!(t.aiding().is_none());
        }
        for (week, tow, ftow) in [
            (-1, 0, 0),
            (1930, 604800000, 0),
            (1930, 18000, 500001),
            (1930, 18000, -500001),
        ] {
            let mut t = t;
            t.week = week;
            t.tow_ms = tow;
            t.ftow_ns = ftow;
            assert!(!t.valid_gps());
        }
        let mut p = [0; 16];
        p[..4].copy_from_slice(&18000u32.to_le_bytes());
        p[8..10].copy_from_slice(&1930i16.to_le_bytes());
        p[11] = 3;
        assert!(GpsTime::parse(&p).unwrap().valid_gps());
        for n in 0..16 {
            assert!(GpsTime::parse(&p[..n]).is_none());
        }
    }

    #[test]
    fn aiding_uses_current_reference_week_and_no_future_step() {
        for week in [1930, 2448, 2559, 2560] {
            let mut t = time();
            t.week = week;
            t.tow_ms = 604_799_999;
            let p = t.aiding().unwrap();
            checksum(&p);
            assert_eq!(&p[2..6], &[0x13, 0, 20, 0]);
            assert_eq!(p[6], 5);
            assert_eq!(&p[10..18], &[0; 8]);
            assert_eq!(p[18], 18);
            assert_eq!(p[19], 147);
            assert_eq!(p[20], week as u8);
            assert_eq!(p[21], week as u8);
            assert_eq!(p[22], 7);
            assert_eq!(p[23], 18);
        }
    }

    #[test]
    fn pulse_gate_and_navigation_preserving_reset_packets() {
        checksum(&GNSS_RESET);
        assert_eq!(&GNSS_RESET[6..10], &[0, 0, 2, 0]);
        for enabled in [false, true] {
            let m10 = m10_pulse_set(enabled);
            checksum(&m10);
            let mut response = m10[6..m10.len() - 2].to_vec();
            response[..2].copy_from_slice(&[1, 0]);
            assert!(m10_pulse_matches(&response, enabled));
            assert!(!m10_pulse_matches(&response, !enabled));
            let m8 = m8_pulse_set([0; 8], enabled);
            checksum(&m8);
            assert!(m8_pulse_matches(&m8[6..38], enabled));
            assert!(!m8_pulse_matches(&m8[6..38], !enabled));
            assert_eq!(u32_at(&m8[6..38], 28) & 1 != 0, enabled);
        }
        let mut t = time();
        for valid in 0..8 {
            t.valid = valid;
            assert_eq!(t.valid_gps(), valid == 3 || valid == 7);
        }
    }

    #[test]
    fn timepulse_poll_and_flags_describe_next_pulse_with_bounded_logging() {
        checksum(&TIM_TP_POLL);
        assert_eq!(&TIM_TP_POLL[2..6], &[0x0d, 1, 0, 0]);
        let mut payload = [0xff; 16];
        payload[8..12].copy_from_slice(&i32::MIN.to_le_bytes());
        for flags in [0, 0x10, 0x20, 0x30, 0xff] {
            payload[14] = flags;
            let pulse = TimePulse::parse(&payload).unwrap();
            assert_eq!(pulse.qerr_ps, i32::MIN);
            assert_eq!(pulse.week, u16::MAX);
            assert_eq!(pulse.reference, 0xff);
            let mut line = std::string::String::new();
            pulse.log(|args| line = std::format!("{args}"));
            assert!(line.contains(if flags & 0x20 == 0 {
                "next_locked=true"
            } else {
                "next_locked=false"
            }));
            assert!(line.contains(if flags & 0x10 == 0 {
                "qerr_valid=true"
            } else {
                "qerr_valid=false"
            }));
            assert!(line.len() < 192);
        }
        for n in 0..16 {
            assert_eq!(TimePulse::parse(&payload[..n]), None);
        }
        assert_eq!(TimePulse::parse(&[0; 17]), None);
    }

    #[test]
    fn m10_profile_is_volatile_complete_and_requires_readback() {
        assert!(TP_KEYS.contains(&(0x40050004, 0))); // suppress unlocked PPS
        assert!(TP_KEYS.contains(&(0x40050005, 100_000))); // retain locked PPS
        assert!(TP_KEYS.contains(&(0x10050009, 1))); // select locked parameters
        let set = m10_pulse_set(true);
        checksum(&set);
        assert_eq!(&set[6..10], &[0, 1, 0, 0]);
        let poll = m10_pulse_poll();
        checksum(&poll);
        assert_eq!(&poll[6..10], &[0, 0, 0, 0]);
        let mut response = set[6..set.len() - 2].to_vec();
        response[0] = 1;
        response[1] = 0; // VALGET layer=RAM, distinct from VALSET RAM bitmask.
        assert!(m10_pulse_matches(&response, true));
        for i in 4..response.len() {
            let mut bad = response.clone();
            bad[i] ^= 1;
            assert!(!m10_pulse_matches(&bad, true));
        }
        for n in 0..response.len() {
            assert!(!m10_pulse_matches(&response[..n], true));
        }
    }

    #[test]
    fn m8_profile_preserves_delay_calibration_and_uses_gps_locked_pulses() {
        let delays = [1, 2, 3, 4, 5, 6, 7, 8];
        let p = m8_pulse_set(delays, true);
        checksum(&p);
        assert_eq!(u32_at(&p[6..38], 16), 0);
        assert_eq!(u32_at(&p[6..38], 20), 100_000);
        assert_eq!(u32_at(&p[6..38], 28), 0xf7);
        assert_eq!(&p[10..14], &delays[..4]);
        assert_eq!(&p[30..34], &delays[4..]);
        assert!(m8_pulse_matches(&p[6..38], true));
        let mut wrong = p[6..38].to_vec();
        wrong[28] ^= 0x80;
        assert!(!m8_pulse_matches(&wrong, true));
        wrong = p[6..38].to_vec();
        wrong[16..20].copy_from_slice(&100_000u32.to_le_bytes());
        assert!(!m8_pulse_matches(&wrong, true));
        checksum(&M8_TIME_OUTPUT);
        checksum(&M8_TIME_POLL);
        assert_eq!(&M8_TIME_OUTPUT[6..14], &[1, 0x20, 0, 1, 0, 0, 0, 0]);
    }

    #[test]
    fn gps_to_utc_sign_midnight_and_week_carry() {
        let t = time();
        let utc = utc_for_gps_second(t.edge_seconds().unwrap());
        assert_eq!(
            utc.date,
            Some(UtcDate {
                year: 2017,
                month: 1,
                day: 1
            })
        );
        assert_eq!(
            utc.time,
            UtcTime {
                hour: 0,
                minute: 0,
                second: 0
            }
        );
        let utc = utc_for_gps_second(t.edge_seconds().unwrap() - 1);
        assert_eq!(
            utc.date,
            Some(UtcDate {
                year: 2016,
                month: 12,
                day: 31
            })
        );
        assert_eq!(utc.time.second, 59);
        let mut t = time();
        t.tow_ms = 0;
        t.ftow_ns = -1;
        assert_eq!(t.edge_seconds(), Some(1930 * 604800));
        t.tow_ms = 604799999;
        t.ftow_ns = 100;
        assert_eq!(t.edge_seconds(), Some(1931 * 604800));
    }

    #[test]
    fn sparse_navigation_pairs_only_when_all_one_hz_pulses_continue() {
        let mut timing = ready();
        let mut t = time();
        assert!(timing
            .pair(t, Some(edge(1, 1_000_000)), Instant::from_micros(1_100_000))
            .is_none());
        t.tow_ms += 10_000;
        assert!(timing
            .pair(
                t,
                Some(edge(11, 11_000_000)),
                Instant::from_micros(11_100_000)
            )
            .is_some());
        t.tow_ms += 10_000;
        // A receiver emitting one PPS per navigation epoch must not pass the
        // consistency check for the requested independent 1 Hz timepulse.
        assert!(timing
            .pair(
                t,
                Some(edge(12, 21_000_000)),
                Instant::from_micros(21_100_000)
            )
            .is_none());
    }

    #[test]
    fn pairing_rejects_duplicates_stale_edges_and_slips_then_recovers() {
        let mut s = ready();
        let mut t = time();
        assert!(s
            .pair(t, Some(edge(1, 1_000_000)), Instant::from_micros(1_100_000))
            .is_none());
        t.tow_ms += 1000;
        assert!(s
            .pair(t, Some(edge(2, 2_000_000)), Instant::from_micros(2_100_000))
            .is_some());
        assert!(s
            .pair(t, Some(edge(2, 2_000_000)), Instant::from_micros(2_200_000))
            .is_none());
        t.tow_ms += 1000;
        assert!(s
            .pair(t, Some(edge(3, 3_000_000)), Instant::from_micros(3_750_001))
            .is_none());
        assert!(s
            .pair(t, Some(edge(3, 3_000_000)), Instant::from_micros(2_999_999))
            .is_none());
        assert!(s
            .pair(t, Some(edge(4, 4_000_000)), Instant::from_micros(4_100_000))
            .is_none()); // skipped capture count / stale epoch
        t.tow_ms += 1000;
        assert!(s
            .pair(t, Some(edge(5, 5_000_000)), Instant::from_micros(5_100_000))
            .is_some());
        let mut wake = Timing::new();
        assert!(wake
            .pair(t, Some(edge(5, 5_000_000)), Instant::from_micros(5_100_000))
            .is_none());
        let mut inaccurate = time();
        inaccurate.accuracy_ns = 500_000_000;
        assert!(inaccurate.edge_seconds().is_none());
        let mut off_grid = time();
        off_grid.tow_ms += 3;
        assert!(off_grid.edge_seconds().is_none());
    }

    #[test]
    fn real_time_anchor_acquires_driver_without_fabricating_a_location() {
        let resources = GpsResources::<128, 2, 8, 1>::new();
        let pps = edge(1, 1_000_000);
        resources.publish_binary_time(
            utc_for_gps_second(time().edge_seconds().unwrap()),
            Instant::from_micros(1_100_000),
            pps,
            20_000_002,
        );
        assert!(resources.latest_fix().is_none());
        assert_eq!(resources.stats().num_fixes, 0);
        assert!(resources.stats().got_first_fix);
        let c = resources.latest_time_correlation().unwrap();
        assert_eq!(c.pps_count, Some(1));
        let anchor = raylar_time_service::gps::correlation_to_anchor(c).unwrap();
        assert_eq!(anchor.utc.seconds, 1_483_228_800);
        assert_eq!(anchor.system_time, pps.timestamp);
        assert_eq!(anchor.quality.uncertainty_us, 20_101);
        let mut estimator = raylar_time_service::TimeEstimator::new(Default::default());
        assert!(estimator.ingest(anchor));
        assert_eq!(
            estimator.state().system_to_utc(pps.timestamp).unwrap(),
            anchor.utc
        );
    }

    #[test]
    fn accuracy_must_be_strictly_below_ten_ms_before_aiding_or_pps_pairing() {
        let mut s = ready();
        let mut t = GpsTime {
            week: 2448,
            tow_ms: 467489000,
            ftow_ns: 94070,
            valid: 3,
            leap: 18,
            accuracy_ns: 20_020_000,
        };
        for accuracy in [20_020_000, 20_000_002, 10_000_000, u32::MAX] {
            t.accuracy_ns = accuracy;
            assert!(!t.valid_gps());
            assert!(t.edge_seconds().is_none());
            assert!(t.aiding().is_none());
            assert!(s
                .pair(t, Some(edge(1, 1_000_000)), Instant::from_micros(1_100_000))
                .is_none());
        }
        t.accuracy_ns = 9_999_999;
        assert!(t.aiding().is_some());
        // Rejected epochs must not seed the consecutive-epoch check.
        assert!(s
            .pair(t, Some(edge(1, 1_000_000)), Instant::from_micros(1_100_000))
            .is_none());
        t.tow_ms += 1000;
        let (second, pps) = s
            .pair(t, Some(edge(2, 2_000_000)), Instant::from_micros(2_100_000))
            .unwrap();
        let resources = GpsResources::<128, 2, 8, 1>::new();
        resources.publish_binary_time(
            utc_for_gps_second(second),
            Instant::from_micros(2_100_000),
            pps,
            t.accuracy_ns,
        );
        let a = raylar_time_service::gps::correlation_to_anchor(
            resources.latest_time_correlation().unwrap(),
        )
        .unwrap();
        assert_eq!(a.quality.uncertainty_us, 10_100);
        let mut estimator = raylar_time_service::TimeEstimator::new(Default::default());
        assert!(estimator.ingest(a));
        assert!(resources.latest_fix().is_none());
    }
}
