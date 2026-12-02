#![no_std]

//! UTC-aligned RPC scheduling. Configuration owns parsing and persistence;
//! callers supply time, the shared RPC context and an event observer.
mod calendar;
mod model;
mod service;
mod view;
pub use view::{ScheduleView, ViewCalls};

pub use calendar::{position, Position, Repeat};
pub use model::{
    Chain, Phase, Schedule, MAX_CHAIN_COMMANDS, MAX_COMMAND_BYTES, MAX_SCHEDULE_BYTES, MAX_SLOTS,
    MAX_STATES,
};
pub use service::{Event, RunStatus, Scheduler, Status, TransitionResult};
pub const FORMAT_VERSION: u16 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    UnsupportedFormat,
    InvalidSlots,
    InvalidState,
    DuplicateState,
    MissingState,
    Capacity,
    Corrupt,
    Checksum,
    InvalidTime,
    Rpc(raylar_rpc_service::Error),
}
impl From<raylar_rpc_service::Error> for Error {
    fn from(error: raylar_rpc_service::Error) -> Self {
        Self::Rpc(error)
    }
}
pub type Result<T> = core::result::Result<T, Error>;

#[cfg(test)]
extern crate std;
#[cfg(test)]
mod tests;
