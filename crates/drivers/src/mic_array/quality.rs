//! Hardware-only, exact-rate profiles for the existing 96 MHz MDF clock.
//! CIC, reshape /4 and HPF all run in the MDF. DMA PCM is already at the
//! requested output rate; no software decimation or DC blocking is permitted.

use super::{
    CicScale, Decimation, Error, MdfKernelClock, MicrophoneConfig, MicrophoneMode,
    MicrophonePreset, ReshapeFilter, SampleRate, SincFilter,
};

pub const RATES: [u32; 7] = [2_000, 4_000, 8_000, 16_000, 32_000, 48_000, 96_000];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QualityProfile {
    pub output_rate_hz: u32,
    pub capture: MicrophoneConfig,
}

impl QualityProfile {
    /// Select an exact hardware output rate and enable the hardware HPF.
    /// Lower rates use the microphone's supported lower clock bands rather
    /// than capturing faster PCM and decimating it in software.
    pub fn new(output_rate_hz: u32, mode: MicrophoneMode) -> Result<Self, Error> {
        let (rate, sinc, decimation, scale) = match output_rate_hz {
            2_000 => (
                SampleRate::Hz2000,
                SincFilter::Sinc4,
                50,
                CicScale::DbMinus14_5,
            ),
            4_000 => (
                SampleRate::Hz4000,
                SincFilter::Sinc4,
                50,
                CicScale::DbMinus14_5,
            ),
            8_000 => (
                SampleRate::Hz8000,
                SincFilter::Sinc4,
                50,
                CicScale::DbMinus14_5,
            ),
            16_000 => (
                SampleRate::Hz16000,
                SincFilter::Sinc4,
                50,
                CicScale::DbMinus14_5,
            ),
            32_000 => (
                SampleRate::Hz32000,
                SincFilter::Sinc5,
                25,
                CicScale::DbMinus18_1,
            ),
            48_000 => (
                SampleRate::Hz48000,
                SincFilter::Sinc5,
                10,
                CicScale::DbPlus21_6,
            ),
            96_000 => (
                SampleRate::Hz96000,
                SincFilter::Sinc5,
                5,
                CicScale::DbPlus51_7,
            ),
            _ => return Err(Error::UnsupportedSampleRate),
        };
        Ok(Self {
            output_rate_hz,
            capture: MicrophoneConfig {
                mode,
                sample_rate: rate,
                decimation: Decimation::Ratio(decimation),
                sinc_filter: sinc,
                reshape_filter: ReshapeFilter::DecimateBy4,
                cic_scale: scale,
                kernel_clock: MdfKernelClock::Pll3Q96Mhz,
                high_pass_filter: true,
                ..MicrophoneConfig::from_preset(MicrophonePreset::ReferenceSinc5_16Khz)
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_rates_are_exact_full_scale_safe_and_hardware_filtered() {
        for rate in RATES {
            let profile = QualityProfile::new(rate, MicrophoneMode::Mono).unwrap();
            let Decimation::Ratio(cic) = profile.capture.decimation else {
                panic!()
            };
            assert!(cic <= profile.capture.sinc_filter.max_pdm_decimation());
            assert!(super::super::cic_output_bits(profile.capture.sinc_filter, cic) <= 26);
            let pdm = profile.capture.sample_rate.hz() * u32::from(cic) * 4;
            assert!(
                matches!(pdm, 380_000..=640_000 | 730_000..=1_020_000 | 1_170_000..=1_700_000 | 1_900_000..=2_600_000 | 2_900_000..=3_400_000)
            );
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
            assert_eq!(actual_pdm / u32::from(cic) / 4, rate);
            assert_eq!(profile.capture.sample_rate.hz(), rate);
            assert_eq!(profile.capture.reshape_filter, ReshapeFilter::DecimateBy4);
            assert!(profile.capture.high_pass_filter);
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
