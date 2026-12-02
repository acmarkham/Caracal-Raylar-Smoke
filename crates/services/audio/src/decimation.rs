//! Streaming, unity-gain, antialiased power-of-two PCM decimation. Each /2
//! stage uses a symmetric 95-tap Q30 Kaiser halfband FIR with >85 dB rejection
//! from 0.30 cycles/input and <0.002 dB ripple through 0.20 cycles/input.
//! State persists across DMA blocks; all stages reset at a new capture epoch.

#[path = "halfband.rs"]
mod coefficients;
use coefficients::TAPS;

// The generated halfband has zero odd taps except its center.
const _: () = {
    let mut tap = 1;
    while tap < 47 {
        assert!(TAPS[tap] == 0);
        tap += 2;
    }
};

// Keep the rare full-width overflow case out of the normal PCM path. The
// opaque cold call prevents LLVM from factoring two SMULL products back into
// a much slower 64x64 multiply on Cortex-M33.
#[cold]
#[inline(never)]
fn wide_pair(coefficient: i32, a: i32, b: i32) -> i64 {
    i64::from(coefficient) * (i64::from(a) + i64::from(b))
}

#[inline(always)]
fn weighted_pair(coefficient: i32, a: i32, b: i32) -> i64 {
    match a.checked_add(b) {
        Some(pair) => i64::from(coefficient) * i64::from(pair),
        None => wide_pair(coefficient, a, b),
    }
}

#[derive(Clone, Copy)]
struct Halfband {
    // Mirrored history makes every convolution window contiguous. Avoid a
    // modulo/division for each tap on the Cortex-M capture path.
    history: [i32; 190],
    cursor: usize,
    phase: bool,
}

impl Halfband {
    const fn new() -> Self {
        Self {
            history: [0; 190],
            cursor: 0,
            phase: false,
        }
    }

    fn push(&mut self, sample: i32) -> Option<i32> {
        let newest = self.cursor;
        self.history[newest] = sample;
        self.history[newest + 95] = sample;
        self.cursor = if newest == 94 { 0 } else { newest + 1 };
        self.phase = !self.phase;
        if self.phase {
            return None;
        }
        let window = &self.history[self.cursor..self.cursor + 95];
        let mut sum = i64::from(window[47]) * i64::from(TAPS[47]);
        for age in (0..47).step_by(2) {
            sum += weighted_pair(TAPS[age], window[age], window[94 - age]);
        }
        let rounded = (sum + (1 << 29)) >> 30;
        Some(rounded.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
    }
}

pub struct FirDecimator {
    stages: [Halfband; 4],
    levels: usize,
}

/// Per-channel antialias decimation, with a 5 Hz one-pole DC blocker only when
/// the profile bypasses the hardware HPF (`software-dc-blocker` opt-in).
/// Hardware filtering is the default. No floating point is used on target.
pub struct PcmFilter {
    decimator: FirDecimator,
    dc_q16: i64,
    alpha_q20: i64,
}

impl PcmFilter {
    pub fn new(profile: &crate::QualityProfile) -> Self {
        // round((1 - exp(-2*pi*5/Fs)) * 2^20), verified on the host.
        let alpha_q20 = match profile.output_rate_hz {
            2_000 => 16342,
            4_000 => 8203,
            8_000 => 4110,
            16_000 => 2057,
            32_000 => 1029,
            48_000 => 686,
            96_000 => 343,
            _ => unreachable!("validated quality profile"),
        };
        Self {
            decimator: FirDecimator::new(profile.software_decimation).unwrap(),
            dc_q16: 0,
            alpha_q20: if profile.capture.high_pass_filter {
                0
            } else {
                alpha_q20
            },
        }
    }

    // Cortex-M startup copies .data.* into executable SRAM. Keep the hot
    // streaming kernels there so flash wait states do not consume the array's
    // capture/encoding budget. No manual copying or raw pointers are needed.
    #[cfg_attr(
        all(target_arch = "arm", feature = "stm32"),
        link_section = ".data.audio_filter"
    )]
    #[inline(never)]
    pub fn push(&mut self, sample: i32) -> Option<i32> {
        let sample = self.decimator.push(sample)?;
        if self.alpha_q20 == 0 {
            return Some(sample);
        }
        let sample = i64::from(sample);
        self.dc_q16 += (((sample << 16) - self.dc_q16) * self.alpha_q20) >> 20;
        Some((sample - (self.dc_q16 >> 16)).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
    }
}

impl FirDecimator {
    pub fn new(factor: u8) -> Option<Self> {
        if !matches!(factor, 1 | 2 | 4 | 8 | 16) {
            return None;
        }
        Some(Self {
            stages: [Halfband::new(); 4],
            levels: factor.trailing_zeros() as usize,
        })
    }

    #[cfg_attr(
        all(target_arch = "arm", feature = "stm32"),
        link_section = ".data.audio_filter"
    )]
    #[inline(never)]
    pub fn push(&mut self, mut sample: i32) -> Option<i32> {
        for stage in &mut self.stages[..self.levels] {
            sample = stage.push(sample)?;
        }
        Some(sample)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    #[test]
    fn mirrored_history_is_bit_exact_with_direct_convolution() {
        let mut random = 0x12345678u32;
        let input: std::vec::Vec<i32> = (0..2048)
            .map(|_| {
                random ^= random << 13;
                random ^= random >> 17;
                random ^= random << 5;
                random as i32
            })
            .collect();
        let mut filter = Halfband::new();
        for (index, &sample) in input.iter().enumerate() {
            let actual = filter.push(sample);
            if index % 2 == 0 {
                assert_eq!(actual, None);
                continue;
            }
            let sum: i64 = TAPS
                .iter()
                .enumerate()
                .map(|(age, &tap)| {
                    i64::from(tap) * index.checked_sub(age).map_or(0, |at| i64::from(input[at]))
                })
                .sum();
            let expected =
                ((sum + (1 << 29)) >> 30).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
            assert_eq!(actual, Some(expected), "sample {index}");
        }
    }

    #[test]
    fn factors_preserve_dc_gain_and_exact_counts_across_arbitrary_blocks() {
        for factor in [1, 2, 4, 8, 16] {
            let mut filter = FirDecimator::new(factor).unwrap();
            let mut count = 0;
            for sample in 0..16_003 {
                if let Some(value) = filter.push(1_000_000) {
                    count += 1;
                    if sample > 4096 {
                        assert!((value - 1_000_000).abs() <= 1);
                    }
                }
            }
            assert_eq!(count, 16_003 / usize::from(factor));
        }
        assert!(FirDecimator::new(3).is_none());
    }

    fn rms(frequency_hz: f64) -> f64 {
        let mut filter = FirDecimator::new(16).unwrap();
        let mut sum = 0.0;
        let mut count = 0;
        for index in 0..64_000 {
            let sample = (1_000_000.0
                * (2.0 * core::f64::consts::PI * frequency_hz * index as f64 / 32_000.0).sin())
                as i32;
            if let Some(value) = filter.push(sample) {
                if index >= 4096 {
                    sum += (value as f64).powi(2);
                    count += 1;
                }
            }
        }
        (sum / count as f64).sqrt()
    }

    #[test]
    fn low_rate_conversion_preserves_passband_and_rejects_aliases() {
        assert!((rms(200.0) / (1_000_000.0 / 2.0f64.sqrt()) - 1.0).abs() < 0.001);
        assert!(rms(1500.0) < 50.0); // >83 dB below a passband sine.
    }

    #[test]
    fn full_width_input_does_not_overflow_accumulator() {
        let mut filter = FirDecimator::new(16).unwrap();
        for index in 0..4096 {
            let _ = filter.push(if index & 1 == 0 { i32::MAX } else { i32::MIN });
        }
    }

    #[test]
    fn hardware_hpf_path_preserves_decimated_pcm_at_every_rate() {
        use raylar_drivers::mic_array::MicrophoneMode;
        for rate in crate::RATES {
            let mut profile = crate::QualityProfile::new(rate, MicrophoneMode::Mono).unwrap();
            profile.capture.high_pass_filter = true;
            let mut filter = PcmFilter::new(&profile);
            let mut decimator = FirDecimator::new(profile.software_decimation).unwrap();
            let mut random = 0x12345678u32;
            let mut count = 0;
            for _ in 0..4099 {
                random ^= random << 13;
                random ^= random >> 17;
                random ^= random << 5;
                let actual = filter.push(random as i32);
                assert_eq!(actual, decimator.push(random as i32), "rate {rate}");
                count += usize::from(actual.is_some());
            }
            assert_eq!(count, 4099 / usize::from(profile.software_decimation));
        }
    }

    #[test]
    fn selected_dc_blocking_path_is_consistent_at_every_rate() {
        use raylar_drivers::mic_array::MicrophoneMode;
        for rate in crate::RATES {
            let profile = crate::QualityProfile::new(rate, MicrophoneMode::Mono).unwrap();
            let mut filter = PcmFilter::new(&profile);
            let mut last = 0;
            for _ in 0..profile.capture.sample_rate.hz() {
                if let Some(value) = filter.push(100_000) {
                    last = value;
                }
            }
            // A hardware-filtered stream must pass through unchanged here;
            // software mode must remove DC without relying on real hardware.
            let expected = if profile.capture.high_pass_filter {
                100_000
            } else {
                0
            };
            assert!((last - expected).abs() <= 1, "rate {rate}");
        }
    }
}
