//! Bounded L4/M10 acquisition diagnostics. Times are monotonic milliseconds.
//! Layouts/keys: u-blox M10 SPG 5.10, UBX-21035062 R03, sections 3/4.
use core::fmt::{Arguments, Write};
use raylar_drivers::gps::ublox;

const SPAN: [u8; 8] = ublox::packet(10, 0x31, &[]);
const RF: [u8; 8] = ublox::packet(10, 0x38, &[]);
const SAT: [u8; 8] = ublox::packet(1, 0x35, &[]);
const SIG: [u8; 8] = ublox::packet(1, 0x43, &[]);
const STATUS: [u8; 8] = ublox::packet(1, 3, &[]);
// CFG-HW-RF_LNA_MODE, active RAM layer. Read only: never guess antenna gain.
const LNA: [u8; 16] = ublox::packet(6, 0x8b, &[0, 0, 0, 0, 0x57, 0, 0xa3, 0x20]);
// CFG-MSGOUT-UBX_RXM_SFRBX_UART1. RAM only, never BBR/flash.
const SFRBX_ON: [u8; 17] = ublox::packet(6, 0x8a, &[0, 1, 0, 0, 0x32, 2, 0x91, 0x20, 1]);
pub const SFRBX_OFF: [u8; 17] = ublox::packet(6, 0x8a, &[0, 1, 0, 0, 0x32, 2, 0x91, 0x20, 0]);
const SFRBX_CHECK: [u8; 16] = ublox::packet(6, 0x8b, &[0, 0, 0, 0, 0x32, 2, 0x91, 0x20]);

fn kind(class: u8, id: u8) -> Option<usize> {
    match (class, id) {
        (10, 0x31) => Some(0),
        (10, 0x38) => Some(1),
        (1, 0x35) => Some(2),
        (1, 0x43) => Some(3),
        (1, 3) => Some(4),
        (6, 0x8b) => Some(5),
        (1, 7) => Some(6),
        _ => None,
    }
}

pub struct Acquisition {
    pub active: bool,
    pub anchors_at_start: u32,
    next_ms: u64,
    slot: u8,
    waiting: u8,
    lna_seen: bool,
    sfrbx: bool,
    config_pending: bool,
    sample: [usize; 2],
    log_second: u64,
    log_count: u8,
    pub suppressed: u32,
    pub malformed: u32,
    subframes: [u16; 8],
    gps_subframes: u8,
    last: [u8; 4],
    stop_attempt: u8,
    next_stop_ms: u64,
}

impl Acquisition {
    pub fn new(now_ms: u64, anchors: u32) -> Self {
        Self {
            active: true,
            anchors_at_start: anchors,
            next_ms: now_ms,
            slot: 0,
            waiting: 0,
            lna_seen: false,
            sfrbx: false,
            config_pending: false,
            sample: [0; 2],
            log_second: 0,
            log_count: 0,
            suppressed: 0,
            malformed: 0,
            subframes: [0; 8],
            gps_subframes: 0,
            last: [0; 4],
            stop_attempt: 7,
            next_stop_ms: 0,
        }
    }

    /// Initial diagnostics span clock calibration, even after UTC acquisition.
    /// Later wakes still require a newly accepted anchor, not retained holdover.
    pub fn calibrated_anchor_received(
        &self,
        accepted_anchors: u32,
        calibration_locked: bool,
    ) -> bool {
        self.active && calibration_locked && accepted_anchors != self.anchors_at_start
    }

    /// One additional request per second, with no catch-up bursts after delays.
    /// SPAN/RF: 4 s; SAT/SIG: 16 s; SFRBX: 8 s in every 32 s.
    pub fn poll(
        &mut self,
        now_ms: u64,
        mut log: impl FnMut(Arguments<'_>),
    ) -> Option<&'static [u8]> {
        if !self.active {
            // Confirm the volatile event stream really stopped. Three bounded
            // OFF/readback pairs tolerate a lost command/response. No polls in
            // standby: the transport calls us only while awake.
            if self.stop_attempt >= 7 || now_ms < self.next_stop_ms {
                return None;
            }
            if self.stop_attempt == 6 {
                self.stop_attempt = 7;
                log(format_args!(
                    "GNSS DIAG SFRBX disable unconfirmed after 3 attempts"
                ));
                return None;
            }
            self.next_stop_ms = now_ms + 500;
            self.stop_attempt += 1;
            return Some(if self.stop_attempt % 2 == 1 {
                &SFRBX_OFF
            } else {
                &SFRBX_CHECK
            });
        }
        if now_ms < self.next_ms {
            return None;
        }
        self.next_ms = now_ms + 1000;
        let slot = self.slot;
        self.slot = (slot + 1) % 32;
        let command: &[u8] = match slot {
            6 => {
                self.sfrbx = true;
                self.config_pending = true;
                &SFRBX_ON
            }
            14 => {
                self.sfrbx = false;
                self.config_pending = true;
                &SFRBX_OFF
            }
            15 => {
                self.summary(&mut log);
                &STATUS
            }
            _ => match slot % 16 {
                2 => &SAT,
                3 => &SIG,
                7 if !self.lna_seen => &LNA,
                11 => &ublox::NAV_PVT,
                15 => &STATUS,
                _ if slot % 4 == 0 => &SPAN,
                _ if slot % 4 == 1 => &RF,
                _ => return None,
            },
        };
        if let Some(k) = kind(command[2], command[3]) {
            self.waiting |= 1 << k;
        }
        Some(command)
    }

    pub fn finish(&mut self, mut log: impl FnMut(Arguments<'_>)) {
        self.active = false;
        self.sfrbx = false;
        self.summary(&mut log);
        self.waiting = 0;
        self.stop_attempt = 0;
        self.next_stop_ms = 0;
    }

    fn summary(&mut self, log: &mut impl FnMut(Arguments<'_>)) {
        log(format_args!(
            "GNSS DIAG RXM-SFRBX gps={} sbas={} gal={} bds={} imes={} qzss={} glo={} other={} gps_sf_mask={:02x}",
            self.subframes[0],
            self.subframes[1],
            self.subframes[2],
            self.subframes[3],
            self.subframes[4],
            self.subframes[5],
            self.subframes[6],
            self.subframes[7],
            self.gps_subframes
        ));
        if self.last[3] == 0 {
            log(format_args!(
                "GNSS DIAG decode last=none malformed={} suppressed={} unanswered_mask={:02x}",
                self.malformed, self.suppressed, self.waiting
            ));
        } else {
            log(format_args!(
                "GNSS DIAG decode last_gnss={} sv={} sig={} words={} malformed={} suppressed={} unanswered_mask={:02x}",
                self.last[0],
                self.last[1],
                self.last[2],
                self.last[3],
                self.malformed,
                self.suppressed,
                self.waiting
            ));
        }
        self.subframes = [0; 8];
        self.gps_subframes = 0;
        self.last = [0; 4];
    }

    /// Consume one response per poll. Ignore unsolicited streams and late data
    /// after PPS. No allocations, raw subframe dumps or satellite-sized arrays.
    pub fn frame(
        &mut self,
        now_ms: u64,
        class: u8,
        id: u8,
        p: &[u8],
        mut log: impl FnMut(Arguments<'_>),
    ) {
        if !self.active
            && self.stop_attempt < 7
            && (class, id) == (6, 0x8b)
            && p.len() == 9
            && p[..4] == [1, 0, 0, 0]
            && u32_at(p, 4) == 0x20910232
            && p[8] == 0
        {
            self.stop_attempt = 7;
            log(format_args!("GNSS DIAG SFRBX disabled verified=RAM"));
        }
        if !self.active {
            return;
        }
        if (class, id) == (2, 0x13) {
            if !self.sfrbx {
                return;
            }
            if p.len() < 8
                || p[6] != 2
                || p[4] == 0
                || p[4] > 10
                || p.len() != 8 + p[4] as usize * 4
            {
                self.malformed = self.malformed.saturating_add(1);
                return;
            }
            let k = (p[0] as usize).min(7);
            self.subframes[k] = self.subframes[k].saturating_add(1);
            self.last = [p[0], p[1], p[2], p[4]];
            if p[0] == 0 && p[2] == 0 && p[4] == 10 {
                self.gps_subframes |= 1 << ((u32_at(p, 12) >> 8) & 7);
            }
            return;
        }
        if class == 5 && matches!(id, 0 | 1) && p == [6, 0x8a] && self.config_pending {
            self.config_pending = false;
            log(format_args!(
                "GNSS DIAG SFRBX output={} ack={}",
                self.sfrbx,
                id == 1
            ));
            return;
        }
        let (class, id, nak) = if (class, id) == (5, 0) && p.len() == 2 {
            (p[0], p[1], true)
        } else {
            (class, id, false)
        };
        let Some(k) = kind(class, id) else {
            return;
        };
        if self.waiting & (1 << k) == 0 {
            return;
        }
        // A UART profile readback can overlap a diagnostic VALGET during recovery.
        if (class, id) == (6, 0x8b) && !nak && (p.len() < 8 || u32_at(p, 4) != 0x20a30057) {
            return;
        }
        self.waiting &= !(1 << k);
        if nak {
            log(format_args!(
                "GNSS DIAG unsupported class={:02x} id={:02x}",
                class, id
            ));
            return;
        }
        let cursor = usize::from(id == 0x43);
        let sample = self.sample[cursor];
        if now_ms / 1000 != self.log_second {
            self.log_second = now_ms / 1000;
            self.log_count = 0;
        }
        let valid = decode(class, id, p, sample, |args| {
            if self.log_count < 4 {
                self.log_count += 1;
                log(args);
            } else {
                self.suppressed = self.suppressed.saturating_add(1);
            }
        });
        if !valid {
            self.malformed = self.malformed.saturating_add(1);
        }
        if valid && class == 1 && matches!(id, 0x35 | 0x43) {
            self.sample[cursor] = sample.wrapping_add(2);
        }
        if valid && (class, id) == (6, 0x8b) {
            self.lna_seen = true;
        }
    }
}

fn u16_at(p: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([p[i], p[i + 1]])
}
fn u32_at(p: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(p[i..i + 4].try_into().unwrap())
}
fn groups(p: &[u8], header: usize, count: usize, width: usize) -> bool {
    p.len() == header + count * width
}

fn decode(class: u8, id: u8, p: &[u8], sample: usize, mut log: impl FnMut(Arguments<'_>)) -> bool {
    match (class, id) {
        (10, 0x31) if p.len() >= 4 && p[0] == 0 && groups(p, 4, p[1] as usize, 272) => {
            for (i, b) in p[4..].chunks_exact(272).enumerate() {
                let mut peaks = heapless::String::<64>::new();
                for band in b[..256].chunks_exact(8) {
                    let _ = write!(peaks, "{:02x}", band.iter().max().unwrap());
                }
                let peak = b[..256]
                    .iter()
                    .enumerate()
                    .max_by_key(|(_, v)| **v)
                    .unwrap();
                log(format_args!(
                    "GNSS DIAG MON-SPAN block={} center_hz={} span_hz={} res_hz={} pga_db={} peak_bin={} peak_qdb={}",
                    i,
                    u32_at(b, 264),
                    u32_at(b, 256),
                    u32_at(b, 260),
                    b[268],
                    peak.0,
                    peak.1
                ));
                log(format_args!(
                    "GNSS DIAG SPAN32 block={} max8_qdb_hex={}",
                    i, peaks
                ));
            }
        }
        (10, 0x38) if p.len() >= 4 && p[0] == 0 && groups(p, 4, p[1] as usize, 24) => {
            for b in p[4..].chunks_exact(24) {
                log(format_args!(
                    "GNSS DIAG MON-RF block={} jam={} ant_status={} ant_power={} post={:08x} noise={} agc={} cw={} ofs_i={} mag_i={} ofs_q={} mag_q={}",
                    b[0],
                    b[1] & 3,
                    b[2],
                    b[3],
                    u32_at(b, 4),
                    u16_at(b, 12),
                    u16_at(b, 14),
                    b[16],
                    b[17] as i8,
                    b[18],
                    b[19] as i8,
                    b[20]
                ));
            }
        }
        (1, id @ (0x35 | 0x43))
            if p.len() >= 8
                && p[4] == if id == 0x35 { 1 } else { 0 }
                && groups(p, 8, p[5] as usize, if id == 0x35 { 12 } else { 16 }) =>
        {
            let sat = id == 0x35;
            let width = if sat { 12 } else { 16 };
            let name = if sat { "NAV-SAT" } else { "NAV-SIG" };
            let (mut signals, mut locked, mut used, mut eph, mut strongest) =
                (0u8, 0u8, 0u8, 0u8, 0u8);
            for b in p[8..].chunks_exact(width) {
                let cno = b[if sat { 2 } else { 6 }];
                let flags = if sat {
                    u32_at(b, 8)
                } else {
                    u16_at(b, 10) as u32
                };
                signals += u8::from(cno > 0);
                locked += u8::from((if sat { flags as u8 & 7 } else { b[7] }) >= 4);
                used += u8::from(flags & 8 != 0);
                eph += u8::from(sat && flags & (1 << 11) != 0);
                strongest = strongest.max(cno);
            }
            if sat {
                log(format_args!(
                    "GNSS DIAG {} tow_ms={} count={} signals={} locked={} used={} eph={} max_cno={}",
                    name,
                    u32_at(p, 0),
                    p[5],
                    signals,
                    locked,
                    used,
                    eph,
                    strongest
                ));
            } else {
                log(format_args!(
                    "GNSS DIAG {} tow_ms={} count={} signals={} locked={} used={} max_cno={}",
                    name,
                    u32_at(p, 0),
                    p[5],
                    signals,
                    locked,
                    used,
                    strongest
                ));
            }
            // Rotate two detail records through all entries; no per-SV log burst.
            let count = p[5] as usize;
            for n in 0..count.min(2) {
                let index = (sample.wrapping_add(n)) % count;
                let b = &p[8 + index * width..8 + (index + 1) * width];
                if sat {
                    log(format_args!(
                        "GNSS DIAG SAT gnss={} sv={} cno={} elev={} az={} residual_dm={} flags={:08x}",
                        b[0],
                        b[1],
                        b[2],
                        b[3] as i8,
                        u16_at(b, 4) as i16,
                        u16_at(b, 6) as i16,
                        u32_at(b, 8)
                    ));
                } else {
                    log(format_args!(
                        "GNSS DIAG SIG gnss={} sv={} sig={} cno={} quality={} residual_dm={} flags={:04x}",
                        b[0],
                        b[1],
                        b[2],
                        b[6],
                        b[7],
                        u16_at(b, 4) as i16,
                        u16_at(b, 10)
                    ));
                }
            }
        }
        (1, 3) if p.len() == 16 => {
            log(format_args!(
                "GNSS DIAG NAV-STATUS tow_ms={} fix={} flags={:02x} ttff_ms={} uptime_ms={}",
                u32_at(p, 0),
                p[4],
                p[5],
                u32_at(p, 8),
                u32_at(p, 12)
            ));
        }
        (1, 7) if p.len() == 92 => {
            log(format_args!(
                "GNSS DIAG NAV-PVT tow_ms={} fix={} valid={:02x} flags={:02x} sats={} tacc_ns={} pdop_centi={} hacc_mm={}",
                u32_at(p, 0),
                p[20],
                p[11],
                p[21],
                p[23],
                u32_at(p, 12),
                u16_at(p, 76),
                u32_at(p, 40)
            ));
        }
        (6, 0x8b) if p.len() == 9 && p[..4] == [1, 0, 0, 0] && u32_at(p, 4) == 0x20a30057 => {
            let mode = match p[8] {
                0 => "NORMAL",
                1 => "LOWGAIN",
                2 => "BYPASS",
                _ => "UNKNOWN",
            };
            log(format_args!(
                "GNSS DIAG CFG-HW-RF_LNA_MODE={} ({}) layer=RAM",
                p[8], mode
            ));
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{string::String, vec::Vec};

    fn response(class: u8, id: u8, p: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        assert!(decode(class, id, p, 0, |a| lines.push(std::format!("{a}"))));
        for line in &lines {
            assert!(line.len() <= 192, "{} bytes: {}", line.len(), line);
        }
        for n in 0..p.len() {
            assert!(!decode(class, id, &p[..n], 0, |_| panic!(
                "truncated message emitted"
            )));
        }
        lines
    }

    #[test]
    fn rf_polls_continue_after_first_anchor_through_initial_calibration() {
        let mut acquisition = Acquisition::new(0, 0);
        let mut rf_polls = [0; 2];
        for second in 0u32..640 {
            // UTC is acquired at 3 s; calibration stays unlocked for ten minutes.
            assert!(!acquisition.calibrated_anchor_received(second.saturating_sub(2), false));
            if let Some(command) = acquisition.poll(u64::from(second) * 1000, |_| {}) {
                if command == SPAN {
                    rf_polls[0] += 1;
                }
                if command == RF {
                    rf_polls[1] += 1;
                }
            }
        }
        assert_eq!(rf_polls, [160, 160]);
        assert!(acquisition.calibrated_anchor_received(637, true));
        acquisition.finish(|_| {});
        assert!(!acquisition.calibrated_anchor_received(638, true));
        let wake = Acquisition::new(700_000, 637);
        assert!(!wake.calibrated_anchor_received(637, true));
        assert!(wake.calibrated_anchor_received(638, true));
    }

    #[test]
    fn staggered_rates_do_not_catch_up_after_a_stall() {
        let mut acquisition = Acquisition::new(0, 42);
        let mut counts = [0; 7];
        let (mut enabled, mut disabled) = (0, 0);
        for second in 0..64 {
            if let Some(command) = acquisition.poll(second * 1000, |_| {}) {
                let (a, b) = ublox::ubx_checksum(&command[2..command.len() - 2]);
                assert_eq!(&command[command.len() - 2..], &[a, b]);
                if command == SFRBX_ON {
                    enabled += 1;
                } else if command == SFRBX_OFF {
                    disabled += 1;
                } else {
                    counts[kind(command[2], command[3]).unwrap()] += 1;
                }
            }
            assert!(acquisition.poll(second * 1000, |_| {}).is_none());
        }
        assert_eq!(counts, [16, 16, 4, 4, 4, 4, 4]);
        assert_eq!((enabled, disabled), (2, 2));
        acquisition.poll(100_000, |_| {});
        assert!(acquisition.poll(100_001, |_| {}).is_none());
    }

    #[test]
    fn pps_stop_ignores_late_frames_and_verifies_output_off_then_wake_rearms() {
        let mut acquisition = Acquisition::new(0, 17);
        acquisition.poll(0, |_| {});
        acquisition.finish(|_| {});
        let mut lines = Vec::new();
        acquisition.frame(1, 10, 0x31, &[0; 276], |a| lines.push(std::format!("{a}")));
        assert!(lines.is_empty());
        assert_eq!(acquisition.poll(1, |_| {}), Some(SFRBX_OFF.as_slice()));
        assert!(acquisition.poll(499, |_| {}).is_none());
        assert_eq!(acquisition.poll(501, |_| {}), Some(SFRBX_CHECK.as_slice()));
        let mut readback = [1, 0, 0, 0, 0x32, 2, 0x91, 0x20, 1];
        acquisition.frame(502, 6, 0x8b, &readback, |_| panic!("still on"));
        assert_eq!(acquisition.poll(1001, |_| {}), Some(SFRBX_OFF.as_slice()));
        readback[8] = 0;
        acquisition.frame(1002, 6, 0x8b, &readback, |a| {
            lines.push(std::format!("{a}"))
        });
        assert!(lines[0].contains("disabled verified=RAM"));
        for second in 2..64 {
            assert!(acquisition.poll(second * 1000, |_| {}).is_none());
        }
        let mut wake = Acquisition::new(65_000, 18);
        assert!(wake.active);
        assert_eq!(wake.anchors_at_start, 18);
        assert_eq!(wake.poll(65_000, |_| {}), Some(SPAN.as_slice()));
        assert!(!wake.lna_seen);
    }

    #[test]
    fn lost_disable_readback_has_bounded_retries() {
        let mut acquisition = Acquisition::new(0, 0);
        acquisition.finish(|_| {});
        let (mut requests, mut warnings) = (0, 0);
        for tick in 0..100 {
            requests += usize::from(acquisition.poll(tick * 500, |_| warnings += 1).is_some());
        }
        assert_eq!((requests, warnings), (6, 1));
    }

    #[test]
    fn spectrum_and_rf_offsets_units_and_record_sizes() {
        let mut span = [0; 548];
        span[1] = 2;
        for b in span[4..].chunks_exact_mut(272) {
            for (i, value) in b[..256].iter_mut().enumerate() {
                *value = i as u8;
            }
            b[256..260].copy_from_slice(&10_000_000u32.to_le_bytes());
            b[260..264].copy_from_slice(&39_062u32.to_le_bytes());
            b[264..268].copy_from_slice(&1_575_420_000u32.to_le_bytes());
            b[268] = 42;
        }
        let lines = response(10, 0x31, &span);
        assert_eq!(lines.len(), 4);
        assert!(lines[0].contains(
            "center_hz=1575420000 span_hz=10000000 res_hz=39062 pga_db=42 peak_bin=255 peak_qdb=255"
        ));
        assert!(
            lines[1].ends_with("070f171f272f373f474f575f676f777f878f979fa7afb7bfc7cfd7dfe7eff7ff")
        );
        let mut rf = [255; 28];
        rf[..4].copy_from_slice(&[0, 1, 0, 0]);
        rf[4..8].copy_from_slice(&[0, 3, 3, 0]);
        rf[21] = 128;
        let lines = response(10, 0x38, &rf);
        assert!(
            lines[0].contains("jam=3 ant_status=3 ant_power=0 post=ffffffff noise=65535 agc=65535")
        );
        assert!(lines[0].contains("ofs_i=-128"));
    }

    #[test]
    fn full_m10_signal_reply_fits_task_framer_and_has_bounded_detail() {
        let mut signals = [0; 1160];
        signals[5] = 72;
        for b in signals[8..].chunks_exact_mut(16) {
            b[0] = 2;
            b[1] = 19;
            b[6] = 45;
            b[7] = 5;
            b[10] = 9;
        }
        let lines = response(1, 0x43, &signals);
        assert_eq!(lines.len(), 3);
        assert!(lines[0].contains("count=72 signals=72 locked=72 used=72"));
        let packet = ublox::packet::<1168>(1, 0x43, &signals);
        let mut framer = ublox::BoundedFramer::<1200>::default();
        let mut accepted = 0;
        for byte in packet {
            if let Some(ublox::Frame::Ubx { payload, .. }) = framer.push(byte) {
                assert_eq!(payload, &signals);
                accepted += 1;
            }
        }
        assert_eq!((accepted, framer.rejected), (1, 0));
        assert!(core::mem::size_of::<Acquisition>() < 192);
        let mut satellites = [0; 872];
        satellites[4] = 1;
        satellites[5] = 72;
        for b in satellites[8..].chunks_exact_mut(12) {
            b[2] = 40;
            b[8] = 12;
            b[9] = 8;
        }
        assert!(
            response(1, 0x35, &satellites)[0]
                .contains("count=72 signals=72 locked=72 used=72 eph=72")
        );
    }

    #[test]
    fn sfrbx_counts_decoding_without_raw_logging_and_reports_zero_windows() {
        let mut acquisition = Acquisition::new(0, 0);
        for second in 0..=6 {
            acquisition.poll(second * 1000, |_| {});
        }
        let mut frame = [0; 48];
        frame[..8].copy_from_slice(&[0, 22, 0, 0, 10, 3, 2, 0]);
        frame[12..16].copy_from_slice(&(3u32 << 8).to_le_bytes());
        for _ in 0..200 {
            acquisition.frame(7000, 2, 0x13, &frame, |_| panic!("raw subframe logged"));
        }
        acquisition.frame(7000, 2, 0x13, &frame[..47], |_| {});
        assert_eq!(acquisition.malformed, 1);
        let mut lines = Vec::new();
        acquisition.summary(&mut |a| lines.push(std::format!("{a}")));
        assert!(lines[0].contains("gps=200"));
        assert!(lines[0].contains("gps_sf_mask=08"));
        acquisition.summary(&mut |a| lines.push(std::format!("{a}")));
        assert!(lines[2].contains("gps=0"));
    }

    #[test]
    fn lna_readback_is_read_only_and_unsupported_requests_are_bounded() {
        assert_eq!(&LNA[6..10], &[0, 0, 0, 0]);
        let p = [1, 0, 0, 0, 0x57, 0, 0xa3, 0x20, 2];
        assert!(response(6, 0x8b, &p)[0].contains("RF_LNA_MODE=2 (BYPASS)"));
        let mut acquisition = Acquisition::new(0, 0);
        acquisition.poll(0, |_| {});
        let mut lines = 0;
        for _ in 0..100 {
            acquisition.frame(100, 5, 0, &[10, 0x31], |_| lines += 1);
        }
        assert_eq!(lines, 1);
        let mut wrong = p;
        wrong[0] = 2;
        assert!(!decode(6, 0x8b, &wrong, 0, |_| {}));
    }

    #[test]
    fn delayed_responses_are_limited_to_four_records_in_a_second() {
        let mut acquisition = Acquisition::new(0, 0);
        for second in 0..4 {
            acquisition.poll(second * 1000, |_| {});
        }
        let mut span = [0; 548];
        span[1] = 2;
        let mut rf = [0; 28];
        rf[1] = 1;
        let mut lines = 0;
        acquisition.frame(4000, 10, 0x31, &span, |_| lines += 1);
        assert_eq!(lines, 4);
        acquisition.frame(4000, 10, 0x38, &rf, |_| lines += 1);
        assert_eq!(lines, 4);
        assert_eq!(acquisition.suppressed, 1);
        // Duplicate unsolicited packets do not consume the log queue.
        acquisition.frame(5000, 10, 0x38, &rf, |_| lines += 1);
        assert_eq!(lines, 4);
    }

    #[test]
    fn satellite_detail_visits_every_entry_instead_of_only_strong_signals() {
        let mut p = [0; 8 + 12 * 7];
        p[4] = 1;
        p[5] = 7;
        for (i, b) in p[8..].chunks_exact_mut(12).enumerate() {
            b[1] = i as u8 + 1;
        }
        let mut seen = [false; 7];
        for sample in (0..14).step_by(2) {
            decode(1, 0x35, &p, sample, |a| {
                let line = std::format!("{a}");
                for (i, entry) in seen.iter_mut().enumerate() {
                    *entry |= line.contains(&std::format!("sv={} ", i + 1));
                }
            });
        }
        assert!(seen.iter().all(|v| *v));
    }
}
