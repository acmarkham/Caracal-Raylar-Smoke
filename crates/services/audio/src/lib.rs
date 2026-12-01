#![no_std]

//! Synchronous audio control boundary. Capture backends own hardware changes,
//! reader coordination and readiness. RPC never changes a PCM ring's format.

use raylar_audiosource::AudioFormat;
use raylar_rpc_service::{ControlError, ControlResult};

pub mod decimation;
pub mod rpc;
pub mod startup;
#[cfg(feature = "stm32")]
pub mod stm32;
pub use raylar_drivers::mic_array::quality::{QualityProfile, RATES};

pub trait AudioControl {
    fn set_enabled(&mut self, enabled: bool) -> ControlResult;
    fn set_sampling_rate(&mut self, frequency_hz: u32) -> ControlResult;
    fn set_channel_count(&mut self, channels: u8) -> ControlResult;
}

/// Adapter for the existing, immutable-format capture pipeline. Enable changes
/// go through the owning application's capture/power policy callback. Format
/// setters accept the current value, and explicitly reject reconfiguration.
/// A backend with coordinated reconfiguration can implement `AudioControl`
/// directly without changing the RPC interface.
pub struct FixedFormatAudio<F> {
    format: AudioFormat,
    set_enabled: F,
}

impl<F: FnMut(bool) -> ControlResult> FixedFormatAudio<F> {
    pub const fn new(format: AudioFormat, set_enabled: F) -> Self {
        Self {
            format,
            set_enabled,
        }
    }
}

impl<F: FnMut(bool) -> ControlResult> AudioControl for FixedFormatAudio<F> {
    fn set_enabled(&mut self, enabled: bool) -> ControlResult {
        (self.set_enabled)(enabled)
    }

    fn set_sampling_rate(&mut self, frequency_hz: u32) -> ControlResult {
        if frequency_hz == self.format.sample_rate_hz {
            Ok(())
        } else {
            Err(ControlError::UnsupportedValue)
        }
    }

    fn set_channel_count(&mut self, channels: u8) -> ControlResult {
        if channels == self.format.channels {
            Ok(())
        } else {
            Err(ControlError::UnsupportedValue)
        }
    }
}
