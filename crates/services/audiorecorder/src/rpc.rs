//! Recording owns both the typed format and its RPC declarations.

use core::marker::PhantomData;
use raylar_rpc_service::{
    rpc_command, Command, Configuration, ControlResult, Error, Result, RpcType, Type, Value,
};

pub const FORMAT: &str = "recording.format";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingFormat {
    Wav = 0,
    Flac = 1,
}

impl RpcType for RecordingFormat {
    const TYPE: Type = Type::Enum("recording.Format");
    fn from_value(value: Value) -> Option<Self> {
        match value {
            Value::Enum {
                kind: "recording.Format",
                value: 0,
            } => Some(Self::Wav),
            Value::Enum {
                kind: "recording.Format",
                value: 1,
            } => Some(Self::Flac),
            _ => None,
        }
    }
    fn into_value(self) -> Value {
        Value::Enum {
            kind: "recording.Format",
            value: self as u32,
        }
    }
}

pub trait RecordingControl {
    /// Must finish synchronously; reject changes while a file/session is open.
    fn set_format(&mut self, format: RecordingFormat) -> ControlResult;
}

/// Control for a firmware pipeline whose recorder/container was selected at
/// startup. A change requires rebuilding its readers and codec buffers.
pub struct FixedFormatRecording {
    format: RecordingFormat,
}
impl FixedFormatRecording {
    pub const fn new(format: RecordingFormat) -> Self {
        Self { format }
    }
}
impl RecordingControl for FixedFormatRecording {
    fn set_format(&mut self, format: RecordingFormat) -> ControlResult {
        if format == self.format {
            Ok(())
        } else {
            Err(raylar_rpc_service::ControlError::UnsupportedValue)
        }
    }
}

pub trait Context {
    fn recording(&mut self) -> Option<&mut (dyn RecordingControl + '_)>;
}

pub struct Commands<C: ?Sized>(PhantomData<fn(&mut C)>);

impl<C: Context + ?Sized> Commands<C> {
    pub const COMMANDS: [Command<C>; 1] = [
        rpc_command!("recording.set_format", "recording", C, set_format, (format: RecordingFormat) -> ())
            .with_configuration(Configuration { variants: &[("wav", 0), ("flac", 1)], ..Configuration::new(FORMAT, 30) }),
    ];
}

fn set_format<C: Context + ?Sized>(context: &mut C, format: RecordingFormat) -> Result<()> {
    context
        .recording()
        .ok_or(Error::ServiceUnavailable {
            service: "recording",
        })?
        .set_format(format)
        .map_err(|error| error.at("recording", 0))
}
