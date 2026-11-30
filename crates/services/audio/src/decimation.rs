//! Streaming, unity-gain, antialiased power-of-two PCM decimation. Each /2
//! stage uses a symmetric 95-tap Q30 Kaiser halfband FIR with >85 dB rejection
//! from 0.30 cycles/input and <0.002 dB ripple through 0.20 cycles/input.
//! State persists across DMA blocks; all stages reset at a new capture epoch.

#[path = "halfband.rs"]
mod coefficients;
use coefficients::TAPS;

#[derive(Clone, Copy)]
struct Halfband {
    history: [i32; 95],
    cursor: usize,
    phase: bool,
}

impl Halfband {
    const fn new() -> Self {
        Self {
            history: [0; 95],
            cursor: 0,
            phase: false,
        }
    }

    fn push(&mut self, sample: i32) -> Option<i32> {
        let newest = self.cursor;
        self.history[newest] = sample;
        self.cursor = (newest + 1) % 95;
        self.phase = !self.phase;
        if self.phase {
            return None;
        }
        let at = |age: usize| self.history[(newest + 95 - age) % 95] as i64;
        let mut sum = at(47) * i64::from(TAPS[47]);
        for (age, &coefficient) in TAPS[..47].iter().enumerate() {
            if coefficient != 0 {
                sum += i64::from(coefficient) * (at(age) + at(94 - age));
            }
        }
        let rounded = (sum + (1 << 29)) >> 30;
        Some(rounded.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
    }
}

pub struct FirDecimator {
    stages: [Halfband; 4],
    levels: usize,
}

/// Complete per-channel PCM filter: antialias decimation followed by a 5 Hz
/// DC blocker. This preserves bass at high rates where the hardware HPF would
/// otherwise move its corner to 60 Hz. No floating point is used on target.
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
            alpha_q20,
        }
    }

    pub fn push(&mut self, sample: i32) -> Option<i32> {
        let sample = i64::from(self.decimator.push(sample)?);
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
    fn dc_blocker_settles_at_every_rate_without_rate_dependent_bass_loss() {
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
            assert!(last.abs() <= 1);
        }
    }
}
