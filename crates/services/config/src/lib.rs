#![no_std]

//! Bounded startup configuration: SD replaces flash, omitted SD properties
//! always come from firmware defaults. Only opted-in RPC setters are replayed.
//! No parser, journal or transaction path allocates.

mod json;
#[cfg(feature = "l4")]
pub mod l4;
mod manager;
pub mod persistence;
mod schedule_json;
mod snapshot;
#[cfg(feature = "u5")]
pub mod u5;

pub use manager::{ConfigurationManager, Persistence, Report, Source, Validator};
pub use snapshot::{Plan, Setting, Snapshot};
pub const SCHEMA_VERSION: u32 = 1;
pub const MAX_PROPERTIES: usize = 16;
pub const MAX_CONFIG_BYTES: usize = 4096;
pub const CONFIG_PATH: &str = "/config.caracal";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Schedule(raylar_scheduler_service::Error),
    Syntax {
        offset: usize,
    },
    UnsupportedSchema,
    UnknownField {
        offset: usize,
    },
    Duplicate(&'static str),
    Missing(&'static str),
    UnknownCommand,
    NotConfigurationSetter,
    InvalidValue(&'static str),
    Capacity,
    SdRead,
    Unsupported {
        property: &'static str,
        code: u16,
    },
    Rpc {
        command: &'static str,
        error: raylar_rpc_service::Error,
    },
    Persistence(persistence::Error),
    RecoveryFailed,
}

pub type Result<T> = core::result::Result<T, Error>;

impl From<raylar_scheduler_service::Error> for Error {
    fn from(error: raylar_scheduler_service::Error) -> Self {
        Self::Schedule(error)
    }
}

/// SD adapters distinguish absence from malformed/oversized/unreadable files.
#[derive(Clone, Copy, Debug)]
pub enum SdInput<'a> {
    Missing,
    File(&'a [u8]),
    Failed(Error),
}

#[cfg(test)]
extern crate std;
#[cfg(test)]
mod tests;
