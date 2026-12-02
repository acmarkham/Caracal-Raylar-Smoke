//! Quality-first, exact-rate profiles for the existing 96 MHz MDF clock.
//! SINC5 stays within the full-scale CIC limit (R <= 32), reshape /4 remains
//! enabled, and PDM stays in the microphone's high-performance clock bands.

use super::{
    CicScale, Decimation, Error, MdfKernelClock, MicrophoneConfig, MicrophoneMode,
    MicrophonePreset, ReshapeFilter, SampleRate, SincFilter,
};

pub const RATES: [u32; 7] = [2_000, 4_000, 8_000, 16_000, 32_000, 48_000, 96_000];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QualityProfile {
    pub output_rate_hz: u32,
    pub capture: MicrophoneConfig,
    /// Power-of-two FIR decimation after the hardware filter.
    pub software_decimation: u8,
}

impl QualityProfile {
    /// Use the hardware HPF by default, accepting its rate-dependent corner.
    /// `software-dc-blocker` opts into the audio service's 5 Hz software path.
    pub fn new(output_rate_hz: u32, mode: MicrophoneMode) -> Result<Self, Error> {
        let (rate, decimation, scale, software_decimation) = match output_rate_hz {
            2_000 => (SampleRate::Hz32000, 25, CicScale::DbMinus18_1, 16),
            4_000 => (SampleRate::Hz32000, 25, CicScale::DbMinus18_1, 8),
            8_000 => (SampleRate::Hz32000, 25, CicScale::DbMinus18_1, 4),
            16_000 => (SampleRate::Hz32000, 25, CicScale::DbMinus18_1, 2),
            32_000 => (SampleRate::Hz32000, 25, CicScale::DbMinus18_1, 1),
            48_000 => (SampleRate::Hz48000, 10, CicScale::DbPlus21_6, 1),
            96_000 => (SampleRate::Hz96000, 5, CicScale::DbPlus51_7, 1),
            _ => return Err(Error::UnsupportedSampleRate),
        };
        Ok(Self {
            output_rate_hz,
            capture: MicrophoneConfig {
                mode,
                sample_rate: rate,
                decimation: Decimation::Ratio(decimation),
                sinc_filter: SincFilter::Sinc5,
                reshape_filter: ReshapeFilter::DecimateBy4,
                cic_scale: scale,
                kernel_clock: MdfKernelClock::Pll3Q96Mhz,
                // The hardware HPF corner scales with capture rate (20/30/60
                // Hz). Software DC blocking is an explicit build-time opt-in.
                high_pass_filter: !cfg!(feature = "software-dc-blocker"),
                ..MicrophoneConfig::from_preset(MicrophonePreset::ReferenceSinc5_16Khz)
            },
            software_decimation,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_rates_are_exact_full_scale_safe_and_use_high_performance_pdm() {
        for rate in RATES {
            let profile = QualityProfile::new(rate, MicrophoneMode::Mono).unwrap();
            let Decimation::Ratio(cic) = profile.capture.decimation else {
                panic!()
            };
            assert!(super::super::cic_output_bits(SincFilter::Sinc5, cic) <= 26);
            let pdm = profile.capture.sample_rate.hz() * u32::from(cic) * 4;
            assert!(matches!(pdm, 1_900_000..=2_600_000 | 2_900_000..=3_400_000));
            assert_eq!(96_000_000 % (2 * pdm), 0);
            let total = (96_000_000 / pdm) as u16;
            let (processing, output) = super::super::mdf_clock_dividers(total).unwrap();
            assert!((1..=128).contains(&processing));
            assert!((2..=16).contains(&output));
            // Model the actual register fields, including their bit widths.
            let register = (u32::from(processing - 1) << 24) | (u32::from(output - 1) << 16);
            let actual_pdm =
                96_000_000 / (((register >> 24) & 127) + 1) / (((register >> 16) & 15) + 1);
            assert_eq!(actual_pdm, pdm);
            assert_eq!(
                profile.capture.sample_rate.hz() / u32::from(profile.software_decimation),
                rate
            );
            assert_eq!(profile.capture.sinc_filter, SincFilter::Sinc5);
            assert_eq!(profile.capture.reshape_filter, ReshapeFilter::DecimateBy4);
            assert_eq!(
                profile.capture.high_pass_filter,
                !cfg!(feature = "software-dc-blocker")
            );
        }
    }

    #[test]
    fn selected_cic_is_the_largest_exact_ratio_with_reshape_and_high_performance_pdm() {
        for rate in [32_000, 48_000, 96_000] {
            let profile = QualityProfile::new(rate, MicrophoneMode::Mono).unwrap();
            let Decimation::Ratio(selected) = profile.capture.decimation else {
                panic!()
            };
            for cic in selected + 1..=32 {
                let pdm = rate * u32::from(cic) * 4;
                assert!(
                    96_000_000 % (2 * pdm) != 0
                        || !matches!(pdm, 1_900_000..=2_600_000 | 2_900_000..=3_400_000)
                );
            }
        }
        assert_eq!(
            QualityProfile::new(44_100, MicrophoneMode::Mono),
            Err(Error::UnsupportedSampleRate)
        );
    }

    #[test]
    fn divider_25_is_factored_instead_of_truncated_in_the_output_clock_field() {
        assert_eq!(super::super::mdf_clock_dividers(50), Some((5, 10)));
        assert_eq!(super::super::mdf_clock_dividers(30), Some((2, 15)));
        assert_eq!(super::super::mdf_clock_dividers(0), None);
    }
}
