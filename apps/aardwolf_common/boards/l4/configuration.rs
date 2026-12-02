//! L4 startup adapter for the shared Configuration Manager and RPC registry.
use aardwolf_common::configuration::{self, Capabilities, Settings};
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};
use raylar_config_service::{l4::L4Flash, persistence::Journal, SdInput, Source};
use raylar_scheduler_service::Schedule;

static ENABLED: AtomicBool = AtomicBool::new(true);
static SCHEDULE: static_cell::StaticCell<Option<Schedule>> = static_cell::StaticCell::new();

pub fn enabled() -> bool {
    ENABLED.load(Relaxed)
}
pub fn set_enabled(enabled: bool) -> raylar_rpc_service::ControlResult {
    ENABLED.store(enabled, Relaxed);
    Ok(())
}
pub fn finalize(schedule: Option<Schedule>) -> Option<&'static Schedule> {
    SCHEDULE.init(schedule).as_ref()
}

pub fn apply(sd: SdInput<'_>, journal: &mut Journal<L4Flash<'_>>) -> Option<Schedule> {
    let (settings, report) =
        configuration::apply(sd, journal, Capabilities::L4).expect("L4 configuration recovery");
    ENABLED.store(settings.audio.enabled, Relaxed);
    let source = match report.source {
        Source::SdCard => "SD",
        Source::Flash => "flash",
        Source::Defaults => "defaults",
    };
    let log = super::LOGGING.register("Scheduler");
    let _ = raylar_logging_service::info!(
        log,
        "configuration source={} persistence={:?}",
        source,
        report.persistence
    );
    if let Some(error) = report.sd_error {
        let _ = raylar_logging_service::warn!(log, "SD rejected {:?}; fallback={}", error, source);
    }
    if let Some(error) = report.flash_error {
        let _ =
            raylar_logging_service::warn!(log, "flash rejected {:?}; fallback={}", error, source);
    }
    report.snapshot.schedule().cloned()
}

#[embassy_executor::task]
pub async fn scheduler_task(schedule: Option<&'static Schedule>) {
    let settings = Settings::compiled();
    let audio = raylar_audio_service::FixedFormatAudio::new(
        raylar_audiosource::AudioFormat::new(
            settings.audio.sampling_rate_hz,
            settings.audio.channel_count,
            1_000_000,
        ),
        set_enabled,
    );
    let recording =
        raylar_audio_recorder_service::rpc::FixedFormatRecording::new(settings.recording.format);
    aardwolf_common::scheduler::run(
        schedule,
        audio,
        recording,
        || super::TIME.time_state(),
        super::LOGGING.register("Scheduler"),
    )
    .await;
}
