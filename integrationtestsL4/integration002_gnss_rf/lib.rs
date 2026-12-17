//! Protocol validation and workload definitions for the isolated L4 RF experiment.
#![no_std]

#[cfg(all(feature = "audio-clock-sweep", feature = "audio-32k"))]
compile_error!("audio sweeps use a nominal 16 kHz codec workload; omit audio-32k");

/// Leaf-only experiment settings. The production board clock profile is unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockSlew {
    VeryHigh,
    Medium,
    Low,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioProfile {
    pub name: &'static str,
    pub divider: u32,
    pub edge: ClockSlew,
    /// Zero preserves the original exact-rate profiles; nonzero is a sweep target.
    pub requested_hz: u32,
}
#[derive(Clone, Copy)]
pub struct AudioRun {
    pub profile: AudioProfile,
    pub mode: Mode,
}
impl AudioProfile {
    pub const fn pdm_hz(self) -> u32 {
        80_000_000 / self.divider
    }
    pub const fn fosr(self) -> u32 {
        self.filter().0
    }
    pub const fn iosr(self) -> u32 {
        self.filter().1
    }
    pub const fn total_decimation(self) -> u32 {
        self.fosr() * self.iosr()
    }
    pub const fn requested(self) -> u32 {
        if self.requested_hz == 0 {
            self.pdm_hz()
        } else {
            self.requested_hz
        }
    }
    pub const fn requested_ratio(self) -> (u32, u32) {
        // This extra target was explicitly requested as 80 MHz / 24.
        if self.requested_hz == 3_333_333 && self.divider == 24 {
            (80_000_000, 24)
        } else {
            (self.requested(), 1)
        }
    }
    pub const fn rate_den(self) -> u32 {
        self.divider * self.total_decimation()
    }
    pub const fn actual_rate(self) -> u32 {
        (80_000_000 + self.rate_den() / 2) / self.rate_den()
    }
    const fn filter(self) -> (u32, u32) {
        if self.requested_hz == 0 {
            assert!(80_000_000 % (self.divider * RATE) == 0);
            return (80_000_000 / (self.divider * RATE), 1);
        }
        // Pick the nearest directly generated PCM rate to RATE. Factor the
        // hardware decimation between FOSR and IOSR to keep Sinc4 gain signed-31-bit.
        let center = 80_000_000 / (self.divider * RATE);
        let mut total = if center > 4 { center - 4 } else { 1 };
        let mut best = (0, 0);
        let mut best_error = u64::MAX;
        let mut best_den = 1u64;
        while total <= center + 5 {
            let mut iosr = 1;
            while iosr <= 256 && iosr <= total {
                if total % iosr == 0 {
                    let fosr = total / iosr;
                    // FOSR=1 bypasses Sinc4; retain the hardware Sinc4 stage.
                    if fosr >= 2
                        && fosr <= 1024
                        && (fosr as u64).pow(4) * iosr as u64 <= i32::MAX as u64
                    {
                        let den = self.divider as u64 * total as u64;
                        let expected = den * RATE as u64;
                        let error = 80_000_000u64.abs_diff(expected);
                        if best.0 == 0 || error * best_den < best_error * den {
                            best = (fosr, iosr);
                            best_error = error;
                            best_den = den;
                        }
                        break;
                    }
                }
                iosr += 1;
            }
            total += 1;
        }
        assert!(best.0 != 0);
        best
    }
    pub const fn shift(self) -> u32 {
        let mut gain = (self.fosr() as u64).pow(4) * self.iosr() as u64;
        let mut shift = 0;
        while gain > (1 << 23) - 1 {
            gain = (gain + 1) / 2;
            shift += 1;
        }
        shift
    }
    pub const fn slew(self) -> &'static str {
        match self.edge {
            ClockSlew::VeryHigh => "very_high",
            ClockSlew::Medium => "medium",
            ClockSlew::Low => "low",
        }
    }
    pub const fn mic_mode(self) -> &'static str {
        let f = self.pdm_hz();
        if f >= 400_000 && f <= 800_000 {
            "low_power"
        } else if f >= 1_000_000 && f <= 3_300_000 {
            "standard"
        } else if f >= 4_100_000 && f <= 4_800_000 {
            "high_performance"
        } else {
            "outside_spec"
        }
    }
    pub const fn duty_ok(self) -> bool {
        let min = if self.pdm_hz() > 4_100_000 { 48 } else { 40 };
        (self.divider / 2) * 100 >= min * self.divider
    }
}
pub const AUDIO_PROFILES: [AudioProfile; 9] = [
    AudioProfile {
        name: "3m2_very_high",
        requested_hz: 0,
        divider: 25,
        edge: ClockSlew::VeryHigh,
    },
    AudioProfile {
        name: "3m2_medium",
        requested_hz: 0,
        divider: 25,
        edge: ClockSlew::Medium,
    },
    AudioProfile {
        name: "2m0_very_high",
        requested_hz: 0,
        divider: 40,
        edge: ClockSlew::VeryHigh,
    },
    AudioProfile {
        name: "2m0_medium",
        requested_hz: 0,
        divider: 40,
        edge: ClockSlew::Medium,
    },
    AudioProfile {
        name: "1m6_very_high",
        requested_hz: 0,
        divider: 50,
        edge: ClockSlew::VeryHigh,
    },
    AudioProfile {
        name: "1m6_medium",
        requested_hz: 0,
        divider: 50,
        edge: ClockSlew::Medium,
    },
    // Preserve case IDs 0..5 in existing logs; append the requested LOW tests.
    AudioProfile {
        name: "3m2_low",
        requested_hz: 0,
        divider: 25,
        edge: ClockSlew::Low,
    },
    AudioProfile {
        name: "2m0_low",
        requested_hz: 0,
        divider: 40,
        edge: ClockSlew::Low,
    },
    AudioProfile {
        name: "1m6_low",
        requested_hz: 0,
        divider: 50,
        edge: ClockSlew::Low,
    },
];

pub const ACTIVE_CHANNELS: [usize; 4] = [1, 3, 5, 7];
pub const LOW_FREQUENCY_TARGETS: [u32; 12] = [
    400_000, 800_000, 1_200_000, 1_600_000, 2_000_000, 2_400_000, 2_800_000, 3_200_000, 3_333_333,
    3_600_000, 4_200_000, 4_800_000,
];
const fn low_target(name: &'static str, target: u32) -> AudioProfile {
    let floor = 80_000_000 / target;
    let a = if floor < 2 {
        2
    } else if floor > 256 {
        256
    } else {
        floor
    };
    let b = if a < 256 { a + 1 } else { a };
    let ea = 80_000_000u64.abs_diff(target as u64 * a as u64);
    let eb = 80_000_000u64.abs_diff(target as u64 * b as u64);
    let divider = if ea * b as u64 <= eb * a as u64 { a } else { b };
    AudioProfile {
        name,
        divider,
        edge: ClockSlew::Low,
        requested_hz: target,
    }
}
pub const LOW_FREQUENCY_PROFILES: [AudioProfile; 12] = [
    low_target("0m4_low", 400_000),
    low_target("0m8_low", 800_000),
    low_target("1m2_low", 1_200_000),
    low_target("1m6_low", 1_600_000),
    low_target("2m0_low", 2_000_000),
    low_target("2m4_low", 2_400_000),
    low_target("2m8_low", 2_800_000),
    low_target("3m2_low", 3_200_000),
    low_target("80m_div24_low", 3_333_333),
    low_target("3m6_low", 3_600_000),
    low_target("4m2_low", 4_200_000),
    low_target("4m8_low", 4_800_000),
];
pub const fn sweep_profiles() -> &'static [AudioProfile] {
    if cfg!(feature = "audio-low-frequency-sweep") {
        &LOW_FREQUENCY_PROFILES
    } else {
        &AUDIO_PROFILES
    }
}
pub const ACTIVE_CLOCK_MASK: u32 = 0xaa << 16;
pub const OVERRUN_MASK: u32 = (1 << 3) | (1 << 2);
pub const fn active_clock_faults(filter0_isr: u32) -> u8 {
    ((filter0_isr & ACTIVE_CLOCK_MASK) >> 16) as u8
}
pub const fn conversion_overruns(filter_isr: u32) -> u32 {
    filter_isr & OVERRUN_MASK
}

/// Change order every round to expose time/order bias; each case has its own quiet control.
pub fn sweep_case(cycle: u32) -> (usize, u32) {
    assert!(cycle > 0);
    let profiles = sweep_profiles();
    let round = (cycle - 1) / profiles.len() as u32;
    let offset = (cycle - 1) % profiles.len() as u32;
    let index = if round % 2 == 0 {
        offset
    } else {
        profiles.len() as u32 - 1 - offset
    };
    (index as usize, round + 1)
}

pub use raylar_drivers::gps::ublox::{
    ascii_field, nav_pvt, packet, poll, version, BoundedFramer, Frame,
};

pub const RATE: u32 = if cfg!(feature = "audio-32k") {
    32_000
} else {
    16_000
};
// Match Aardwolf's compact L4 profile without importing the application.
pub const BLOCK: usize = 256;
pub const FLAC_BLOCK: usize = 256;
pub const SPATIAL_CONFIG: raylar_crcl_encoder_service::Config =
    raylar_crcl_encoder_service::Config {
        block_frames: BLOCK,
        min_shift: 6,
        ..raylar_crcl_encoder_service::Config::cheap()
    };
pub const FLAC_CONFIG: raylar_flac_encoder_service::Config = raylar_flac_encoder_service::Config {
    sample_rate_hz: RATE,
    bits_per_sample: 32,
    block_samples: FLAC_BLOCK,
    prediction: raylar_flac_encoder_service::Prediction::Fixed(1),
};

pub fn recording_header(
    cycle: u32,
    planned_frames: u64,
    origin: u64,
) -> raylar_crcl_encoder_service::Header<'static> {
    use raylar_crcl_encoder_service::{Header, TimeAnchor};
    Header {
        identity: SPATIAL_CONFIG
            .segment_identity("CaracalEvo", cycle, 0, 0)
            .unwrap(),
        sample_rate_hz: RATE,
        reference_format: 2,
        first_source_frame: 0,
        intended_utc_us: 0,
        planned_frames,
        tick_hz: 1_000_000,
        time: TimeAnchor {
            capture_origin_ticks: origin,
            sample_ticks: origin,
            sample_utc_us: 0,
            uncertainty_us: u64::MAX,
            // CRCL requires 1=synchronized or 2=degraded. Use an explicitly
            // degraded laboratory epoch with unbounded UTC uncertainty.
            utc_status: 2,
            calibration_locked: false,
            calibration_ppb: 0,
            gps_pps: None,
            location: None,
        },
        device: "CaracalEvo",
        boot: cycle,
        firmware: env!("CARGO_PKG_VERSION"),
        capture_config: if RATE == 16_000 {
            "{\"test\":\"gnss_rf\",\"pdm_clock_hz\":3200000,\"sinc_order\":4,\"decimation\":200,\"cic_scale\":8,\"hpf_enabled\":false}"
        } else {
            "{\"test\":\"gnss_rf\",\"pdm_clock_hz\":3200000,\"sinc_order\":4,\"decimation\":100,\"cic_scale\":4,\"hpf_enabled\":false}"
        },
        calibration_id: Some("Evo:PB12,PC7,PB6,PB10;rising"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Mode {
    Quiet = 1,
    Cpu = 2,
    Audio = 3,
    Sd = 4,
    Recording = 5,
    ClockOnly = 6,
    CaptureOnly = 7,
}
impl Mode {
    pub const SWEEP: [Self; 4] = [Self::Quiet, Self::ClockOnly, Self::CaptureOnly, Self::Audio];
    pub const ALL: [Self; 5] = [
        Self::Quiet,
        Self::Cpu,
        Self::Audio,
        Self::Sd,
        Self::Recording,
    ];
    pub const fn audio(self) -> bool {
        matches!(self, Self::Audio | Self::Recording | Self::CaptureOnly)
    }
    pub const fn clock(self) -> bool {
        self.audio() || matches!(self, Self::ClockOnly)
    }
    pub const fn sd(self) -> bool {
        matches!(self, Self::Sd | Self::Recording)
    }
}

pub fn u16_at(p: &[u8], i: usize) -> u16 {
    u16::from_le_bytes(p[i..i + 2].try_into().unwrap())
}
pub fn u32_at(p: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(p[i..i + 4].try_into().unwrap())
}

/// Reject unknown layouts rather than making plausible-looking RF measurements.
pub fn rf_blocks(p: &[u8]) -> Option<core::slice::ChunksExact<'_, u8>> {
    if p.len() < 4 || p[0] != 0 || p.len() != 4 + p[1] as usize * 24 {
        return None;
    }
    Some(p[4..].chunks_exact(24))
}
pub fn span_blocks(p: &[u8]) -> Option<core::slice::ChunksExact<'_, u8>> {
    if p.len() < 4 || p[0] != 0 || p.len() != 4 + p[1] as usize * 272 {
        return None;
    }
    Some(p[4..].chunks_exact(272))
}
pub fn sat_blocks(p: &[u8]) -> Option<core::slice::ChunksExact<'_, u8>> {
    if p.len() < 8 || p[4] != 1 || p.len() != 8 + p[5] as usize * 12 {
        return None;
    }
    Some(p[8..].chunks_exact(12))
}

// UBX-CFG-VALSET layers=RAM only; no BBR/flash changes in a bench experiment.
pub const M10_PROFILE: [u8; 39] = packet(
    6,
    0x8a,
    &[
        0, 1, 0, 0, 1, 0, 0xd0, 0x20, 0, 1, 0, 0x74, 0x10, 1, 2, 0, 0x74, 0x10, 0, 1, 0, 0x21,
        0x30, 0xe8, 3, 2, 0, 0x21, 0x30, 1, 0,
    ],
);
pub const M10_PROFILE_GET: [u8; 32] = packet(
    6,
    0x8b,
    &[
        0, 0, 0, 0, 1, 0, 0xd0, 0x20, 1, 0, 0x74, 0x10, 2, 0, 0x74, 0x10, 1, 0, 0x21, 0x30, 2, 0,
        0x21, 0x30,
    ],
);
pub fn profile_matches(p: &[u8]) -> bool {
    if p.len() != 31 || p[..4] != [1, 0, 0, 0] {
        return false;
    }
    let mut pos = 4;
    let mut seen = 0u32;
    while pos + 4 <= p.len() {
        let key = u32_at(p, pos);
        pos += 4;
        let (bit, size, expected) = match key {
            0x20d00001 => (0, 1, 0),
            0x10740001 => (1, 1, 1),
            0x10740002 => (2, 1, 0),
            0x30210001 => (3, 2, 1000),
            0x30210002 => (4, 2, 1),
            _ => return false,
        };
        if pos + size > p.len() || seen & (1 << bit) != 0 {
            return false;
        }
        let value = if size == 1 {
            u16::from(p[pos])
        } else {
            u16_at(p, pos)
        };
        if value != expected {
            return false;
        }
        seen |= 1 << bit;
        pos += size;
    }
    pos == p.len() && seen == 31
}

#[derive(Debug, PartialEq, Eq)]
pub struct Rf {
    pub block: u8,
    pub flags: u8,
    pub ant_status: u8,
    pub ant_power: u8,
    pub post: u32,
    pub noise: u16,
    pub agc: u16,
    pub cw: u8,
    pub ofs_i: i8,
    pub mag_i: u8,
    pub ofs_q: i8,
    pub mag_q: u8,
}
impl Rf {
    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != 24 {
            return None;
        }
        Some(Self {
            block: b[0],
            flags: b[1],
            ant_status: b[2],
            ant_power: b[3],
            post: u32_at(b, 4),
            noise: u16_at(b, 12),
            agc: u16_at(b, 14),
            cw: b[16],
            ofs_i: b[17] as i8,
            mag_i: b[18],
            ofs_q: b[19] as i8,
            mag_q: b[20],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clock_cases_preserve_hardware_rate_gain_and_microphone_limits() {
        for profile in AUDIO_PROFILES {
            assert!((1_000_000..=3_300_000).contains(&profile.pdm_hz()));
            // The sweep is a 16 kHz experiment; 2 MHz has no integer 32 kHz decimator.
            if RATE == 32_000 && profile.divider == 40 {
                continue;
            }
            assert_eq!(80_000_000 % profile.divider, 0);
            assert_eq!(profile.pdm_hz() % RATE, 0);
            assert_eq!(profile.pdm_hz() / profile.fosr(), RATE);
            assert!((1..=1024).contains(&profile.fosr()));
            let gain = (profile.fosr() as u64).pow(4);
            assert!(gain < 1 << 31);
            assert!(gain.div_ceil(1 << profile.shift()) < (1 << 23));
            if profile.shift() > 0 {
                assert!(gain.div_ceil(1 << (profile.shift() - 1)) >= (1 << 23));
            }
            // Integer dividers have at most one input-cycle duty-cycle asymmetry.
            assert!((profile.divider / 2) * 100 / profile.divider >= 40);
        }
        assert_eq!(
            AUDIO_PROFILES[0].shift(),
            if RATE == 16_000 { 8 } else { 4 }
        );
    }
    #[test]
    fn sweep_has_paired_quiet_controls_and_alternating_order() {
        assert_eq!(
            Mode::SWEEP,
            [Mode::Quiet, Mode::ClockOnly, Mode::CaptureOnly, Mode::Audio]
        );
        assert!(!Mode::ClockOnly.audio() && Mode::ClockOnly.clock());
        assert!(Mode::CaptureOnly.audio() && Mode::CaptureOnly.clock());
        assert!(Mode::SWEEP.iter().all(|m| !m.sd()));
        let count = sweep_profiles().len() as u32;
        for i in 0..count {
            assert_eq!(sweep_case(i + 1), (i as usize, 1));
            assert_eq!(sweep_case(i + 1 + count), ((count - 1 - i) as usize, 2));
        }
        assert_eq!(sweep_case(1 + count * 2), (0, 3));
        assert_eq!(
            AUDIO_PROFILES
                .iter()
                .filter(|p| p.edge == ClockSlew::Low)
                .count(),
            3
        );
    }
    #[test]
    fn dfsdm_clock_flags_are_global_and_only_enabled_lanes_are_faults() {
        // Captured from the halted board at cycle 5 / first 1.6 MHz DMA bank.
        let captured = 0x00ff4000;
        assert_eq!(active_clock_faults(captured), 0xaa);
        assert_eq!(conversion_overruns(captured), 0);
        // Disabled channels 0/2/4/6 hold their flags set even in healthy capture.
        assert_eq!(active_clock_faults(0x00554000), 0);
        for ch in ACTIVE_CHANNELS {
            assert_eq!(active_clock_faults(0x00554000 | (1 << (16 + ch))), 1 << ch);
        }
        assert_eq!(conversion_overruns(0x00554008), 8);
        assert_eq!(conversion_overruns(0x4004), 4);
    }
    #[cfg(not(feature = "audio-32k"))]
    #[test]
    fn broad_low_sweep_has_all_targets_nearest_clock_and_safe_hardware_filters() {
        assert_eq!(LOW_FREQUENCY_PROFILES.len(), 12);
        let expected_dividers = [200, 100, 67, 50, 40, 33, 29, 25, 24, 22, 19, 17];
        for (i, p) in LOW_FREQUENCY_PROFILES.iter().enumerate() {
            assert_eq!(p.requested(), LOW_FREQUENCY_TARGETS[i]);
            assert_eq!(p.divider, expected_dividers[i]);
            assert_eq!(p.edge, ClockSlew::Low);
            for d in 2..=256u32 {
                let ours = 80_000_000u64.abs_diff(p.requested() as u64 * p.divider as u64);
                let other = 80_000_000u64.abs_diff(p.requested() as u64 * d as u64);
                assert!(ours * d as u64 <= other * p.divider as u64);
            }
            assert!((2..=1024).contains(&p.fosr()));
            assert!((1..=256).contains(&p.iosr()));
            let gain = (p.fosr() as u64).pow(4) * p.iosr() as u64;
            assert!(gain <= i32::MAX as u64);
            assert!(gain.div_ceil(1 << p.shift()) < 1 << 23);
            let error = 80_000_000u64.abs_diff(p.rate_den() as u64 * RATE as u64);
            assert!(error * 1000 <= 5 * p.rate_den() as u64 * RATE as u64); // <0.5% cadence error.
        }
        assert_eq!(LOW_FREQUENCY_PROFILES[0].mic_mode(), "low_power");
        assert_eq!(LOW_FREQUENCY_PROFILES[1].mic_mode(), "low_power");
        assert_eq!(LOW_FREQUENCY_PROFILES[8].divider, 24);
        assert_eq!(LOW_FREQUENCY_PROFILES[8].divider % 2, 0);
        assert_eq!(
            LOW_FREQUENCY_PROFILES[8].requested_ratio(),
            (80_000_000, 24)
        );
        assert_eq!(LOW_FREQUENCY_PROFILES[8].mic_mode(), "outside_spec");
        assert!(LOW_FREQUENCY_PROFILES[8].duty_ok());
        assert_eq!(LOW_FREQUENCY_PROFILES[9].mic_mode(), "outside_spec");
        assert!(!LOW_FREQUENCY_PROFILES[10].duty_ok());
        assert!(!LOW_FREQUENCY_PROFILES[11].duty_ok());
    }
    #[test]
    fn rf_layout_signed_iq_and_multiple_blocks() {
        let mut p = [0; 52];
        p[1] = 2;
        p[4] = 3;
        p[5] = 2;
        p[16..18].copy_from_slice(&1234u16.to_le_bytes());
        p[18..20].copy_from_slice(&8191u16.to_le_bytes());
        p[20..25].copy_from_slice(&[255, 128, 100, 127, 101]);
        let b = rf_blocks(&p).unwrap().next().unwrap();
        let r = Rf::decode(b).unwrap();
        assert_eq!(
            (r.block, r.flags, r.noise, r.agc, r.cw, r.ofs_i, r.ofs_q),
            (3, 2, 1234, 8191, 255, -128, 127)
        );
        assert_eq!(rf_blocks(&p).unwrap().count(), 2);
        assert!(rf_blocks(&p[..51]).is_none());
        p[0] = 1;
        assert!(rf_blocks(&p).is_none());
    }
    #[test]
    fn spectrum_and_satellite_lengths_are_exact() {
        let mut p = [0; 548];
        p[1] = 2;
        assert_eq!(span_blocks(&p).unwrap().count(), 2);
        assert!(span_blocks(&p[..547]).is_none());
        let mut s = [0; 20];
        s[4] = 1;
        s[5] = 1;
        assert_eq!(sat_blocks(&s).unwrap().count(), 1);
        s[5] = 2;
        assert!(sat_blocks(&s).is_none());
    }
    #[test]
    fn large_spectrum_framing_survives_noise_and_bad_checksum() {
        // A two-block SPAN is larger than many small GPS parsers permit.
        let mut p = [0; 548];
        p[1] = 2;
        let good: [u8; 556] = packet(10, 49, &p);
        let mut f = BoundedFramer::<2048>::default();
        for b in [0xff, 0, 0xb5] {
            f.push(b);
        }
        let mut count = 0;
        for b in good {
            if let Some(Frame::Ubx { payload, .. }) = f.push(b) {
                assert_eq!(payload.len(), 548);
                count += 1;
            }
        }
        assert_eq!(count, 1);
        let mut bad = good;
        bad[555] ^= 1;
        for b in bad {
            assert!(f.push(b).is_none());
        }
        assert_eq!(f.rejected, 1);
    }
    #[test]
    fn workload_matrix_keeps_audio_and_storage_independent() {
        assert_eq!(
            Mode::ALL.map(|m| (m.audio(), m.sd())),
            [
                (false, false),
                (false, false),
                (true, false),
                (false, true),
                (true, true)
            ]
        );
        assert!(caracal_evo::pcm::DfsdmProfile::for_rate(RATE).is_some());
        FLAC_CONFIG.validate().unwrap();
        SPATIAL_CONFIG.validate().unwrap();
    }
    #[test]
    fn receiver_profile_is_ram_only_and_readback_requires_all_keys() {
        assert_eq!(&M10_PROFILE[6..10], &[0, 1, 0, 0]);
        let mut p = [0u8; 31];
        p.copy_from_slice(&M10_PROFILE[6..37]);
        p[0] = 1;
        p[1] = 0;
        assert!(profile_matches(&p));
        p[8] = 1;
        assert!(!profile_matches(&p));
        p[8] = 0;
        p[9..13].copy_from_slice(&0x20d00001u32.to_le_bytes());
        assert!(!profile_matches(&p));
        assert!(!profile_matches(&p[..30]));
    }
    #[test]
    fn real_recording_headers_data_and_finalization_are_accepted_by_both_codecs() {
        use raylar_crcl_encoder_service::{ChannelEncoder, ChannelTransform, Completion};
        use raylar_flac_encoder_service::Encoder;
        let mut output = [0u8; 2048];
        let mut reference = [0i32; FLAC_BLOCK];
        let mut pcm = [0i32; BLOCK * 4];
        for (i, sample) in pcm.iter_mut().enumerate() {
            *sample = (i as i32 - 512) * 31;
        }
        for i in 0..BLOCK {
            reference[i] = pcm[i * 4];
        }
        let header = recording_header(7, 20 * RATE as u64, 123456);
        let mut spatial = ChannelEncoder::<4>::new(SPATIAL_CONFIG).unwrap();
        assert!(spatial.header(&header, &mut output).unwrap() > 92);
        let mut transform = ChannelTransform::<4>::new(&mut pcm, SPATIAL_CONFIG).unwrap();
        while !transform.advance(128).unwrap() {}
        assert!(spatial.data(transform, &mut output).unwrap() <= output.len());
        spatial.commit_data(BLOCK).unwrap();
        let mut flac = Encoder::new(FLAC_CONFIG).unwrap();
        let header_bytes = flac
            .header(
                &mut output,
                &["TITLE=L4 GNSS RF interference test; monotonic time only"],
            )
            .unwrap();
        let frame = flac.encode(&reference, &mut output).unwrap();
        let reference_bytes = header_bytes as u64 + frame.bytes as u64;
        flac.commit(frame).unwrap();
        assert_eq!(flac.samples(), FLAC_BLOCK as u64);
        assert_eq!(
            flac.header(
                &mut output,
                &["TITLE=L4 GNSS RF interference test; monotonic time only"]
            )
            .unwrap(),
            header_bytes
        );
        spatial
            .end(reference_bytes, [0; 32], Completion::EarlyStop, &mut output)
            .unwrap();
    }
}
