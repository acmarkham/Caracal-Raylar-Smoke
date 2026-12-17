//! One application policy for both boards; RAM-dependent block sizes are profiles.
use crate::profile::ACTIVE;
use raylar_crcl_encoder_service::{Algorithm, Config, Prediction};
use raylar_flac_encoder_service::{Config as FlacConfig, Prediction as FlacPrediction};
pub const EPOCH_US: i64 = 1_800_000_000;
pub const MINUTE_US: i64 = 60_000_000;
pub const ACTIVE_MINUTES: usize = 12;
pub const LOG_RESERVE_BYTES: u64 = 100_000_000;
pub const LOG_BUDGET_BYTES: u64 = 1_000_000_000;
pub const FLAC_BLOCK_SAMPLES: usize = ACTIVE.flac_block;
pub const AUDIO_CHANNELS: u8 = ACTIVE.channels;
pub const CRCL_BLOCK_FRAMES: usize = ACTIVE.crcl_block;
pub const CRCL_BITS: u8 = 10;
pub const CRCL_MIN_SHIFT: u8 = 6;
pub const FILL_AUDIO_GAPS: bool = !cfg!(feature = "strict-audio");
pub const SEGMENT_SECONDS: u32 = 60;
pub const SAMPLE_RATE: u32 = if cfg!(any(feature = "bench-l4-32k", feature = "test-l4-32k-quad")) { 32000 } else { 16000 };
pub const FLAC_CONFIG: FlacConfig = FlacConfig {
    sample_rate_hz: SAMPLE_RATE,
    bits_per_sample: 32,
    block_samples: FLAC_BLOCK_SAMPLES,
    prediction: FlacPrediction::Fixed(1),
};
pub const CRCL_CONFIG: Config = Config {
    algorithm: Algorithm::TemporalShiftV2,
    prediction: Prediction::TemporalRice,
    block_frames: CRCL_BLOCK_FRAMES,
    bits: CRCL_BITS,
    min_shift: CRCL_MIN_SHIFT,
    max_abs_pcm: 1 << 23,
};
// This is a worst-case storage admission bound, not a prediction of compression.
pub const AUDIO_FILE_BYTES: u64 = 1024
    + SAMPLE_RATE as u64 * 4 * 61
    + 32 * (SAMPLE_RATE as u64 * 61).div_ceil(FLAC_BLOCK_SAMPLES as u64)
    + 4096
    + (SAMPLE_RATE as u64 * 61).div_ceil(CRCL_BLOCK_FRAMES as u64)
        * CRCL_CONFIG.record_capacity_for_channels(CRCL_BLOCK_FRAMES, AUDIO_CHANNELS as usize)
            as u64
    + 548 * 60
    + 92;
pub const GPS_ON_SECONDS: u64 = 60;
pub const GPS_OFF_SECONDS: u64 = if cfg!(feature = "bench-gps-cycle") {
    30
} else {
    if cfg!(feature = "profile-l4") { 300 } else { 1800 }
};
pub fn gps_phase_config() -> raylar_drivers::gps::PhaseQualifiedShutdownConfig {
    raylar_drivers::gps::PhaseQualifiedShutdownConfig {
        maximum_on_time: embassy_time::Duration::from_secs(if cfg!(feature = "profile-l4") {
            300
        } else {
            180
        }),
        minimum_clean_pps_time: embassy_time::Duration::from_secs(120),
        residual_threshold_us: 250,
        uncertainty_threshold_us: 500,
        consecutive_anchors: 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_format_and_failure_policy() {
        assert_eq!(FLAC_CONFIG.sample_rate_hz, 16000);
        assert_eq!(FLAC_CONFIG.bits_per_sample, 32);
        assert!(CRCL_CONFIG.is_cheap());
        assert_eq!((CRCL_BITS, CRCL_MIN_SHIFT), (10, 6));
        assert_eq!(FILL_AUDIO_GAPS, !cfg!(feature = "strict-audio"));
        assert_eq!(
            gps_phase_config().minimum_clean_pps_time,
            embassy_time::Duration::from_secs(120)
        );
    }
}
