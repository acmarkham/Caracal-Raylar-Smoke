#![no_std]
#![no_main]
#![recursion_limit = "256"]

mod gnss_recovery;
mod incidents;

// Composition owns hardware resources, not recording policy. Only one is
// compiled in each Cargo invocation; the build command invokes both targets.
#[cfg(feature = "board-u5")]
include!("boards/u5/composition.rs");
#[cfg(feature = "board-l4")]
include!("boards/l4/composition.rs");

#[embassy_executor::main]
async fn main(spawner: embassy_executor::Spawner) -> ! {
    run(spawner).await
}
