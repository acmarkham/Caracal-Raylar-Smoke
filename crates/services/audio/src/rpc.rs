//! Service-local declarations; adding a command here extends every composed registry.

use crate::AudioControl;
use core::marker::PhantomData;
use raylar_rpc_service::{rpc_command, Command, Configuration, Error, Result, Value};

pub const ENABLED: &str = "audio.enabled";
pub const SAMPLING_RATE: &str = "audio.sampling_rate_hz";
pub const CHANNEL_COUNT: &str = "audio.channel_count";

pub trait Context {
    /// None means the service has not been constructed or is unavailable.
    fn audio(&mut self) -> Option<&mut (dyn AudioControl + '_)>;
}

pub struct Commands<C: ?Sized>(PhantomData<fn(&mut C)>);

impl<C: Context + ?Sized> Commands<C> {
    pub const COMMANDS: [Command<C>; 3] = [
        rpc_command!("audio.set_enabled", "audio", C, set_enabled, (enabled: bool) -> ())
            .with_configuration(Configuration { quiesce: Some(Value::Bool(false)), ..Configuration::new(ENABLED, 100) }),
        rpc_command!("audio.set_sampling_rate", "audio", C, set_sampling_rate, (frequency_hz: u32) -> ())
            .with_configuration(Configuration { validate: Some(valid_rate), ..Configuration::new(SAMPLING_RATE, 10) }),
        rpc_command!("audio.set_channel_count", "audio", C, set_channel_count, (channels: u8) -> ())
            .with_configuration(Configuration { validate: Some(valid_channels), ..Configuration::new(CHANNEL_COUNT, 20) }),
    ];
}

fn set_enabled<C: Context + ?Sized>(context: &mut C, enabled: bool) -> Result<()> {
    context
        .audio()
        .ok_or(Error::ServiceUnavailable { service: "audio" })?
        .set_enabled(enabled)
        .map_err(|error| error.at("audio", 0))
}

fn valid_rate(value: Value) -> bool {
    matches!(value, Value::U32(rate) if crate::RATES.contains(&rate))
}

fn valid_channels(value: Value) -> bool {
    matches!(value, Value::U8(1 | 4 | 6))
}

fn set_sampling_rate<C: Context + ?Sized>(context: &mut C, frequency_hz: u32) -> Result<()> {
    if !valid_rate(Value::U32(frequency_hz)) {
        return Err(Error::InvalidArgumentValue { index: 0 });
    }
    context
        .audio()
        .ok_or(Error::ServiceUnavailable { service: "audio" })?
        .set_sampling_rate(frequency_hz)
        .map_err(|error| error.at("audio", 0))
}

fn set_channel_count<C: Context + ?Sized>(context: &mut C, channels: u8) -> Result<()> {
    if !valid_channels(Value::U8(channels)) {
        return Err(Error::InvalidArgumentValue { index: 0 });
    }
    context
        .audio()
        .ok_or(Error::ServiceUnavailable { service: "audio" })?
        .set_channel_count(channels)
        .map_err(|error| error.at("audio", 0))
}
