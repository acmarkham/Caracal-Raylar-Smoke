#![no_std]
#[cfg(all(feature = "scheduler-test-clock", feature = "scheduler-sd-test"))]
compile_error!("Select either the compiled output fixture or the SD schedule test");
#[cfg(test)]
extern crate std;

pub mod capture;
pub mod audio_control;
pub mod configuration;
#[cfg(feature = "firmware")]
pub mod cpu;
pub mod outputs;
pub mod policy;
pub mod profile;
pub mod recording;
pub mod rpc;
pub mod scheduler;
pub mod safe_removal;
pub mod settings;

#[cfg(not(feature = "profile-l4"))]
mod radio_config;
pub mod config {
    #[cfg(feature = "profile-l4")]
    pub use crate::evo_config::*;
    #[cfg(not(feature = "profile-l4"))]
    pub use crate::radio_config::*;
    pub use crate::settings::*;
}
#[cfg(feature = "profile-l4")]
#[path = "boards/l4/config.rs"]
mod evo_config;
#[cfg(feature = "profile-l4")]
#[path = "boards/l4/format.rs"]
mod evo_format;
#[cfg(feature = "profile-l4")]
pub use evo_format::*;
pub mod audio_recovery;
#[cfg(feature = "profile-l4")]
pub mod gnss_profile;
#[cfg(feature = "profile-l4")]
pub mod gnss_power;
#[cfg(feature = "profile-l4")]
pub mod gnss_acquisition;
#[cfg(feature = "profile-l4")]
pub mod gnss_time;
pub mod tone;
pub mod ui_policy;

#[cfg(test)]
#[path = "tests/session.rs"]
mod session_tests;
#[cfg(all(test, not(feature = "profile-l4")))]
mod tests;
