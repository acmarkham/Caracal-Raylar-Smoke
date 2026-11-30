//! Service-local declarations; adding a command here extends every composed registry.

use crate::AudioControl;
use core::marker::PhantomData;
use raylar_rpc_service::{rpc_command, Command, Error, Result};

pub trait Context {
    /// None means the service has not been constructed or is unavailable.
    fn audio(&mut self) -> Option<&mut (dyn AudioControl + '_)>;
}

pub struct Commands<C: ?Sized>(PhantomData<fn(&mut C)>);

impl<C: Context + ?Sized> Commands<C> {
    pub const COMMANDS: [Command<C>; 3] = [
        rpc_command!("audio.set_enabled", "audio", C, set_enabled, (enabled: bool) -> ()),
        rpc_command!("audio.set_sampling_rate", "audio", C, set_sampling_rate, (frequency_hz: u32) -> ()),
        rpc_command!("audio.set_channel_count", "audio", C, set_channel_count, (channels: u8) -> ()),
    ];
}

fn set_enabled<C: Context + ?Sized>(context: &mut C, enabled: bool) -> Result<()> {
    context
        .audio()
        .ok_or(Error::ServiceUnavailable { service: "audio" })?
        .set_enabled(enabled)
        .map_err(|error| error.at("audio", 0))
}

fn set_sampling_rate<C: Context + ?Sized>(context: &mut C, frequency_hz: u32) -> Result<()> {
    if !matches!(
        frequency_hz,
        2_000 | 4_000 | 8_000 | 16_000 | 32_000 | 48_000
    ) {
        return Err(Error::InvalidArgumentValue { index: 0 });
    }
    context
        .audio()
        .ok_or(Error::ServiceUnavailable { service: "audio" })?
        .set_sampling_rate(frequency_hz)
        .map_err(|error| error.at("audio", 0))
}

fn set_channel_count<C: Context + ?Sized>(context: &mut C, channels: u8) -> Result<()> {
    if !matches!(channels, 1 | 4 | 6) {
        return Err(Error::InvalidArgumentValue { index: 0 });
    }
    context
        .audio()
        .ok_or(Error::ServiceUnavailable { service: "audio" })?
        .set_channel_count(channels)
        .map_err(|error| error.at("audio", 0))
}
