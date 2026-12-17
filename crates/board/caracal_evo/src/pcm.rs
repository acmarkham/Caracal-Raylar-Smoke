//! Portable PCM interpretation and the exact nominal clock/gain budget.

pub const SYS_HZ: u32 = 80_000_000;
pub const CLOCK_DIVIDER: u32 = if cfg!(feature = "bench-32k") { 50 } else { 40 };
pub const PDM_HZ: u32 = SYS_HZ / CLOCK_DIVIDER;
// Both profiles produce PCM directly in DFSDM, with no software filtering.
pub const SINC_ORDER: u32 = 4;
pub const FOSR: u32 = if cfg!(feature = "bench-32k") { 50 } else { 125 };
pub const IOSR: u32 = 1;
// Largest hardware gain that fits signed 24-bit PCM at each rate.
pub const RIGHT_SHIFT: u32 = if cfg!(feature = "bench-32k") { 0 } else { 5 };
pub const SAMPLE_RATE: u32 = PDM_HZ / FOSR / IOSR;
pub const CIC_GAIN: u64 = (FOSR as u64).pow(SINC_ORDER) * IOSR as u64;
pub const HALF: usize = 512;
pub const RING: usize = HALF * 2;
pub const SNAPSHOT_WORDS: usize = 8192;
pub const WARMUP_BLOCKS: u32 = 64;
pub const QUALIFICATION_BLOCKS: u32 = SAMPLE_RATE * 60 / HALF as u32;

/// Rate-selected clock and hardware decimation. 2 MHz cannot divide exactly to
/// 32 kHz, so that profile uses 1.6 MHz. No software filtering or resampling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DfsdmProfile {
    pub sample_rate_hz: u32,
    pub fosr: u32,
    pub right_shift: u32,
}
impl DfsdmProfile {
    pub const fn for_rate(sample_rate_hz: u32) -> Option<Self> {
        let (fosr, right_shift) = match sample_rate_hz {
            16_000 => (125, 5),
            32_000 => (50, 0),
            _ => return None,
        };
        Some(Self {
            sample_rate_hz,
            fosr,
            right_shift,
        })
    }

    pub const fn clock_divider(self) -> u32 {
        SYS_HZ / (self.sample_rate_hz * self.fosr * IOSR)
    }

    pub const fn pdm_hz(self) -> u32 {
        SYS_HZ / self.clock_divider()
    }
}

/// First sample at/after the UTC start translated to the local sample clock.
/// A DMA packet completed before the start is intentionally not published.
pub fn start_offset(first_sample_us: u64, start_us: u64) -> usize {
    start_us
        .saturating_sub(first_sample_us)
        .saturating_mul(SAMPLE_RATE as u64)
        .div_ceil(1_000_000)
        .min(HALF as u64) as usize
}

/// Same conversion used by the U5 Aardwolf producer: signed 24-bit PCM in i32.
pub const fn pcm24(word: u32) -> i32 {
    (word as i32) >> 8
}

/// Full-scale signed PCM32 for WAV. The 24 significant bits are left aligned;
/// the low byte is zero, never DFSDM status/channel metadata.
pub const fn wav_pcm32(word: u32) -> i32 {
    (word & 0xffff_ff00) as i32
}

#[derive(Clone, Copy)]
pub struct Stats {
    pub count: u32,
    pub min: i32,
    pub max: i32,
    pub sum: i64,
    pub squares: u64,
    pub positive: u32,
    pub negative: u32,
    pub clipped: u32,
    pub bad_metadata: u32,
    pub low_or: u8,
    pub low_and: u8,
}
impl Default for Stats {
    fn default() -> Self {
        Self {
            count: 0,
            min: i32::MAX,
            max: i32::MIN,
            sum: 0,
            squares: 0,
            positive: 0,
            negative: 0,
            clipped: 0,
            bad_metadata: 0,
            low_or: 0,
            low_and: 0xff,
        }
    }
}
impl Stats {
    pub fn add(&mut self, word: u32) {
        let value = pcm24(word);
        self.count += 1;
        self.min = self.min.min(value);
        self.max = self.max.max(value);
        self.sum += value as i64;
        self.squares += (value as i64 * value as i64) as u64;
        self.positive += u32::from(value > 0);
        self.negative += u32::from(value < 0);
        self.clipped += u32::from(value == -8_388_608 || value == 8_388_607);
        // ES0250 2.12.1: L476 RDATACH[2:0] is not implemented. Channel
        // identity comes from the fixed RCH configuration, never these bits.
        // Still reject pending injected conversions and nonzero reserved bits.
        self.bad_metadata += u32::from(word & 0xf8 != 0);
        self.low_or |= value as u8;
        self.low_and &= value as u8;
    }
    pub fn mean_power(&self) -> u64 {
        self.squares / self.count.max(1) as u64
    }
    /// Approximate AC power; integer mean rounding can leave a small residual.
    pub fn ac_mean_power(&self) -> u64 {
        let mean = self.sum / self.count.max(1) as i64;
        self.mean_power().saturating_sub((mean * mean) as u64)
    }
    pub fn peak(&self) -> u32 {
        self.min.unsigned_abs().max(self.max.unsigned_abs())
    }
}

pub fn hash_words(words: &[u32]) -> u32 {
    let mut hash = 0x811c9dc5u32;
    for word in words {
        for byte in word.to_le_bytes() {
            hash = (hash ^ byte as u32).wrapping_mul(0x01000193);
        }
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn startup_profiles_have_exact_hardware_rates_and_safe_gain() {
        for (rate, pdm, divider, fosr, shift, scale) in [
            (16_000, 2_000_000, 40, 125, 5, 7_629_394),
            (32_000, 1_600_000, 50, 50, 0, 6_250_000),
        ] {
            let profile = DfsdmProfile::for_rate(rate).unwrap();
            assert_eq!(
                (
                    profile.pdm_hz(),
                    profile.clock_divider(),
                    profile.fosr,
                    profile.right_shift
                ),
                (pdm, divider, fosr, shift)
            );
            assert_eq!(profile.pdm_hz() / profile.fosr / IOSR, rate);
            assert_eq!(SYS_HZ % (profile.clock_divider() * profile.fosr * IOSR), 0);
            assert_eq!(profile.clock_divider() % 2, 0); // 50% nominal CKOUT duty.
            let gain = (profile.fosr as u64).pow(SINC_ORDER) * IOSR as u64;
            assert!(gain <= i32::MAX as u64);
            assert_eq!(gain >> profile.right_shift, scale);
            assert!(gain >> profile.right_shift < (1 << 23));
        }
        for rate in [0, 8_000, 48_000, 96_000] {
            assert!(DfsdmProfile::for_rate(rate).is_none());
        }
    }
    #[test]
    #[cfg(not(feature = "bench-32k"))]
    fn utc_start_selects_the_first_available_sample_without_a_pre_start_prefix() {
        assert_eq!(start_offset(100_000, 99_000), 0);
        assert_eq!(start_offset(100_000, 100_000), 0);
        assert_eq!(start_offset(100_000, 100_001), 1);
        assert_eq!(start_offset(100_000, 100_062), 1);
        assert_eq!(start_offset(100_000, 100_063), 2);
        assert_eq!(start_offset(100_000, 131_937), 511);
        assert_eq!(start_offset(100_000, 131_938), HALF);
        assert_eq!(start_offset(100_000, u64::MAX), HALF);
    }
    #[test]
    fn pcm_boundaries_and_metadata_do_not_change_samples() {
        for (word, value) in [
            (0x7fffff01, 8_388_607),
            (0x80000001, -8_388_608),
            (0xffffff01, -1),
            (0x00000101, 1),
            (1, 0),
        ] {
            assert_eq!(pcm24(word), value);
            assert_eq!(pcm24(word | 0xfe), value);
        }
    }
    #[test]
    fn exact_rate_and_internal_gain_fit_signed_widths() {
        assert_eq!(
            PDM_HZ,
            if cfg!(feature = "bench-32k") {
                1_600_000
            } else {
                2_000_000
            }
        );
        assert_eq!(
            SAMPLE_RATE,
            if cfg!(feature = "bench-32k") {
                32_000
            } else {
                16_000
            }
        );
        assert_eq!(SYS_HZ % (CLOCK_DIVIDER * FOSR * IOSR), 0);
        assert_eq!(SINC_ORDER, 4);
        assert!(FOSR <= 215);
        assert_eq!(
            CIC_GAIN,
            if cfg!(feature = "bench-32k") {
                6_250_000
            } else {
                244_140_625
            }
        );
        let profile = DfsdmProfile::for_rate(SAMPLE_RATE).unwrap();
        assert_eq!(
            (profile.clock_divider(), profile.fosr, profile.right_shift),
            (CLOCK_DIVIDER, FOSR, RIGHT_SHIFT)
        );
        assert!(CIC_GAIN <= i32::MAX as u64 && CIC_GAIN >> RIGHT_SHIFT < (1 << 23));
        assert_eq!(
            QUALIFICATION_BLOCKS as usize * HALF,
            SAMPLE_RATE as usize * 60
        );
    }
    #[test]
    #[cfg(feature = "bench-32k")]
    fn hardware_32k_start_offset_uses_the_actual_rate() {
        assert_eq!((FOSR, IOSR, RIGHT_SHIFT), (50, 1, 0));
        assert_eq!(start_offset(100_000, 100_031), 1);
        assert_eq!(start_offset(100_000, 100_032), 2);
        assert_eq!(start_offset(100_000, 116_000), HALF);
    }
    #[test]
    fn wav_full_scale_sign_and_little_endian_packing_remove_metadata() {
        for (raw, expected) in [
            (0x7fffffff, 0x7fffff00i32),
            (0x80000007, i32::MIN),
            (0xffffff01, -256),
            (0x00000107, 256),
            (7, 0),
        ] {
            let pcm = wav_pcm32(raw);
            assert_eq!(pcm, expected);
            assert_eq!(pcm >> 8, pcm24(raw));
            assert_eq!(pcm.to_le_bytes()[0], 0);
            assert_eq!(i32::from_le_bytes(pcm.to_le_bytes()), expected);
        }
    }
    #[test]
    fn full_scale_power_needs_more_than_32_bits_and_preserves_sign() {
        let mut s = Stats::default();
        for _ in 0..HALF / 2 {
            s.add(0x80000001);
            s.add(0x7fffff01);
        }
        assert_eq!(s.negative, 256);
        assert_eq!(s.positive, 256);
        assert_eq!(s.sum, -256);
        assert_eq!(s.clipped, 512);
        assert_eq!(s.bad_metadata, 0);
        assert!(s.squares > u32::MAX as u64);
        assert_eq!(s.peak(), 8_388_608);
    }
    #[test]
    fn flags_and_low_pcm_bits_are_checked_independently() {
        let mut s = Stats::default();
        for word in [0x00000101, 0xffffff00, 0x00000211, 0x00000380] {
            s.add(word);
        }
        assert_eq!(s.bad_metadata, 2);
        assert_ne!(s.low_or ^ s.low_and, 0);
        assert_ne!(hash_words(&[0x12345601]), hash_words(&[0x12345701]));
    }
    #[test]
    fn dc_offset_does_not_hide_audio_variation() {
        let mut constant = Stats::default();
        let mut varying = Stats::default();
        for _ in 0..HALF / 2 {
            constant.add(1000 << 8);
            constant.add(1000 << 8);
            varying.add(900 << 8);
            varying.add(1100 << 8);
        }
        assert_eq!(constant.ac_mean_power(), 0);
        assert_eq!(varying.ac_mean_power(), 10_000);
        assert_eq!(varying.negative, 0); // Valid unipolar PCM around a DC bias.
    }
}
