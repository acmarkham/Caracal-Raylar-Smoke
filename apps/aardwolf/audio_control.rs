//! Schedule requests are synchronous; capture owners apply them between files.
use core::cell::Cell;
use embassy_sync::blocking_mutex::{raw::CriticalSectionRawMutex, Mutex};
use raylar_audio_service::{startup::StartupAudio, AudioControl};
use raylar_rpc_service::{ControlError, ControlResult};

use crate::configuration::Capabilities;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub enabled: bool,
    pub rate: u32,
    pub channels: u8,
    /// Includes enable edges, so an exit-disable/entry-enable cannot disappear
    /// when the entire RPC chain runs before the capture task is polled.
    pub revision: u32,
}

impl Request {
    pub fn format(self) -> raylar_audiosource::AudioFormat {
        raylar_audiosource::AudioFormat::new(self.rate, self.channels, 1_000_000)
    }
}

pub struct ScheduledAudio {
    request: Mutex<CriticalSectionRawMutex, Cell<Request>>,
    capabilities: Capabilities,
}

impl ScheduledAudio {
    pub const fn new(capabilities: Capabilities, rate: u32, channels: u8) -> Self {
        Self {
            request: Mutex::new(Cell::new(Request {
                enabled: true,
                rate,
                channels,
                revision: 0,
            })),
            capabilities,
        }
    }

    /// Called at boot, before the scheduler or capture workers can run.
    pub fn initialize(&self, audio: StartupAudio) {
        self.request.lock(|cell| {
            cell.set(Request {
                enabled: audio.enabled,
                rate: audio.sampling_rate_hz,
                channels: audio.channel_count,
                revision: 0,
            })
        });
    }

    pub fn request(&self) -> Request {
        self.request.lock(Cell::get)
    }

    /// A disabled request may stage a temporarily over-budget rate/channel
    /// combination. Enabling validates the complete pair before capture starts.
    pub fn runnable(&self, request: Request) -> bool {
        request.rate * u32::from(request.channels) <= self.capabilities.maximum_scalar_rate
    }

    fn update(&self, change: impl FnOnce(&mut Request)) -> ControlResult {
        self.request.lock(|cell| {
            let old = cell.get();
            let mut next = old;
            change(&mut next);
            if !self.capabilities.supported_rates.contains(&next.rate)
                || !matches!(next.channels, 1 | 4 | 6)
                || next.channels > self.capabilities.maximum_channels
                || (next.enabled && !self.runnable(next))
            {
                return Err(ControlError::UnsupportedValue);
            }
            if next != old {
                next.revision = old.revision.wrapping_add(1);
                cell.set(next);
            }
            Ok(())
        })
    }
}

impl AudioControl for &ScheduledAudio {
    fn set_enabled(&mut self, enabled: bool) -> ControlResult {
        self.update(|r| r.enabled = enabled)
    }
    fn set_sampling_rate(&mut self, frequency_hz: u32) -> ControlResult {
        self.update(|r| r.rate = frequency_hz)
    }
    fn set_channel_count(&mut self, channels: u8) -> ControlResult {
        self.update(|r| r.channels = channels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_on_in_one_rpc_chain_still_requires_a_new_session() {
        let state = ScheduledAudio::new(Capabilities::U5, 16_000, 6);
        let mut control = &state;
        let old = state.request();
        control.set_enabled(false).unwrap();
        control.set_enabled(true).unwrap();
        assert_eq!(state.request().format(), old.format());
        assert_eq!(state.request().revision, old.revision + 2);
    }

    #[test]
    fn disabled_transition_can_cross_an_invalid_intermediate_pair() {
        let state = ScheduledAudio::new(Capabilities::U5, 16_000, 6);
        let mut control = &state;
        assert!(control.set_sampling_rate(96_000).is_err());
        control.set_enabled(false).unwrap();
        control.set_sampling_rate(96_000).unwrap();
        assert!(control.set_enabled(true).is_err());
        assert!(!state.request().enabled);
        control.set_channel_count(1).unwrap();
        control.set_enabled(true).unwrap();
        assert_eq!(state.request().rate, 96_000);
    }

    #[test]
    fn board_limits_and_no_op_requests() {
        let state = ScheduledAudio::new(Capabilities::L4, 16_000, 4);
        let mut control = &state;
        control.set_sampling_rate(16_000).unwrap();
        control.set_channel_count(4).unwrap();
        assert_eq!(state.request().revision, 0);
        assert!(control.set_channel_count(6).is_err());
        assert!(control.set_sampling_rate(8_000).is_err());
        assert_eq!(state.request().revision, 0);
        control.set_sampling_rate(32_000).unwrap();
        assert_eq!(state.request().revision, 1);
    }
}
