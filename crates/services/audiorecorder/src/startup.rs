//! Initial container request, consumed by the recorder owner at construction.
use crate::rpc::{RecordingControl, RecordingFormat};
use raylar_rpc_service::ControlResult;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartupRecording {
    pub format: RecordingFormat,
}
impl RecordingControl for StartupRecording {
    fn set_format(&mut self, format: RecordingFormat) -> ControlResult {
        self.format = format;
        Ok(())
    }
}
