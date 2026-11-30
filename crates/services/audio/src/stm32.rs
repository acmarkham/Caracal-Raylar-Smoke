//! Stop/reconfigure/start adapter. The producer uses `QualityProfile` and the
//! FIR decimator when forwarding DMA PCM to this source. Readers must be dropped
//! between epochs so their codec metadata cannot describe a different rate.

use crate::{AudioControl, QualityProfile};
use raylar_audiosource::{AudioSource, Error as SourceError};
use raylar_drivers::mic_array::{MicrophoneMode, MicrophoneResources};
use raylar_rpc_service::{ControlError, ControlResult};

pub struct Stm32AudioControl<
    'a,
    const CAPACITY: usize,
    const READERS: usize,
    const DMA: usize,
    const WATCHERS: usize,
> {
    source: &'a AudioSource<CAPACITY, READERS>,
    microphones: &'a MicrophoneResources<DMA, WATCHERS>,
    mode: MicrophoneMode,
}

impl<'a, const CAPACITY: usize, const READERS: usize, const DMA: usize, const WATCHERS: usize>
    Stm32AudioControl<'a, CAPACITY, READERS, DMA, WATCHERS>
{
    pub fn new(
        source: &'a AudioSource<CAPACITY, READERS>,
        microphones: &'a MicrophoneResources<DMA, WATCHERS>,
        mode: MicrophoneMode,
    ) -> Self {
        Self {
            source,
            microphones,
            mode,
        }
    }
}

impl<const CAPACITY: usize, const READERS: usize, const DMA: usize, const WATCHERS: usize>
    AudioControl for Stm32AudioControl<'_, CAPACITY, READERS, DMA, WATCHERS>
{
    fn set_enabled(&mut self, enabled: bool) -> ControlResult {
        self.microphones.set_enabled(enabled);
        Ok(())
    }

    fn set_sampling_rate(&mut self, frequency_hz: u32) -> ControlResult {
        let profile =
            QualityProfile::new(frequency_hz, self.mode).map_err(|_| ControlError::InvalidValue)?;
        if !self.microphones.is_stopped() {
            return Err(ControlError::Unavailable);
        }
        let previous = self.source.format();
        let mut format = previous;
        format.sample_rate_hz = frequency_hz;
        self.source
            .reconfigure_stopped(format)
            .map_err(|error| match error {
                SourceError::ReadersActive => ControlError::Unavailable,
                _ => ControlError::UnsupportedValue,
            })?;
        if self.microphones.configure_stopped(profile.capture).is_err() {
            // Capture is stopped throughout this synchronous operation.
            let _ = self.source.reconfigure_stopped(previous);
            return Err(ControlError::Unavailable);
        }
        Ok(())
    }

    fn set_channel_count(&mut self, channels: u8) -> ControlResult {
        if usize::from(channels) == self.mode.channel_count() {
            Ok(())
        } else {
            Err(ControlError::UnsupportedValue)
        }
    }
}
