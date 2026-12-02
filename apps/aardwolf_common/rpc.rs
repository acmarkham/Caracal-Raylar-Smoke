//! Global static RPC registry shared by U5 and L4. Callers lend the live service
//! controls for one synchronous invocation. Absent/busy services report errors.

use raylar_audio_recorder_service::rpc::{self as recording, RecordingControl};
use raylar_audio_service::{rpc as audio, AudioControl};
use raylar_rpc_service::{Registry, Result, Value};

#[derive(Default)]
pub struct Context<'a> {
    pub audio: Option<&'a mut dyn AudioControl>,
    pub recording: Option<&'a mut dyn RecordingControl>,
}

impl audio::Context for Context<'_> {
    fn audio(&mut self) -> Option<&mut (dyn AudioControl + '_)> {
        match &mut self.audio {
            Some(service) => Some(&mut **service),
            None => None,
        }
    }
}

impl recording::Context for Context<'_> {
    fn recording(&mut self) -> Option<&mut (dyn RecordingControl + '_)> {
        match &mut self.recording {
            Some(service) => Some(&mut **service),
            None => None,
        }
    }
}

/// Only service tables are listed here; individual commands live in services.
pub const fn registry<'a>() -> Registry<'a, Context<'a>> {
    const {
        Registry::new(&[
            &audio::Commands::<Context<'a>>::COMMANDS,
            &recording::Commands::<Context<'a>>::COMMANDS,
            &crate::outputs::Commands::<Context<'a>>::COMMANDS,
        ])
    }
}

pub fn invoke(name: &str, arguments: &[Value], context: &mut Context<'_>) -> Result {
    registry().invoke(name, arguments, context)
}

#[cfg(test)]
#[path = "rpc_tests.rs"]
mod tests;
