//! Boot-time service controls. The hardware owner consumes this request before
//! starting capture; setters do not silently reconfigure a running pipeline.
use crate::{AudioControl, RATES};
use raylar_rpc_service::{ControlError, ControlResult};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartupAudio {
    pub enabled: bool,
    pub sampling_rate_hz: u32,
    pub channel_count: u8,
}

impl AudioControl for StartupAudio {
    fn set_enabled(&mut self, enabled: bool) -> ControlResult {
        self.enabled = enabled;
        Ok(())
    }
    fn set_sampling_rate(&mut self, rate: u32) -> ControlResult {
        validate(rate, self.channel_count)?;
        self.sampling_rate_hz = rate;
        Ok(())
    }
    fn set_channel_count(&mut self, channels: u8) -> ControlResult {
        validate(self.sampling_rate_hz, channels)?;
        self.channel_count = channels;
        Ok(())
    }
}

pub fn validate(rate: u32, channels: u8) -> ControlResult {
    if !RATES.contains(&rate) || !matches!(channels, 1 | 4 | 6) {
        return Err(ControlError::InvalidValue);
    }
    Ok(())
}
