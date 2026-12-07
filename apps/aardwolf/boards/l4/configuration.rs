//! L4 startup adapter for the shared Configuration Manager and RPC registry.
use aardwolf::configuration::{self, Capabilities, Settings};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering::Relaxed};
use raylar_config_service::persistence::{FrozenJournal, RecordLocation};
use raylar_config_service::{l4::L4Flash, persistence::Journal, SdInput, Source};
use raylar_scheduler_service::ScheduleView;

pub static CONTROL: aardwolf::audio_control::ScheduledAudio =
    aardwolf::audio_control::ScheduledAudio::new(
        Capabilities::L4,
        aardwolf::settings::SAMPLE_RATE,
        4,
    );
static APPLIED_REVISION: AtomicU32 = AtomicU32::new(0);
static CHANNELS: AtomicU8 = AtomicU8::new(4);
static SAMPLE_RATE: AtomicU32 = AtomicU32::new(aardwolf::settings::SAMPLE_RATE);
static SCHEDULED: AtomicBool = AtomicBool::new(false);
static JOURNAL: static_cell::StaticCell<FrozenJournal<L4Flash<'static>>> =
    static_cell::StaticCell::new();

pub fn enabled() -> bool {
    let request = CONTROL.request();
    request.enabled && request.revision == APPLIED_REVISION.load(Relaxed)
}
pub fn pending() -> bool {
    CONTROL.request().revision != APPLIED_REVISION.load(Relaxed)
}
/// Called only by the recorder owner after closing files and stopping DMA.
pub fn commit(request: aardwolf::audio_control::Request) {
    CHANNELS.store(request.channels, Relaxed);
    SAMPLE_RATE.store(request.rate, Relaxed);
    APPLIED_REVISION.store(request.revision, Relaxed);
}
pub fn channels() -> u8 {
    CHANNELS.load(Relaxed)
}
pub fn sample_rate() -> u32 {
    SAMPLE_RATE.load(Relaxed)
}
pub fn hardware_profile() -> caracal_evo::pcm::DfsdmProfile {
    caracal_evo::pcm::DfsdmProfile::for_rate(sample_rate()).expect("validated L4 rate")
}
pub fn audio_file_bytes() -> u64 {
    let mut settings = Settings::compiled();
    settings.audio.sampling_rate_hz = sample_rate();
    settings.audio.channel_count = channels();
    settings.audio_file_bytes()
}
pub fn scheduled() -> bool {
    SCHEDULED.load(Relaxed)
}
pub fn set_enabled(enabled: bool) -> raylar_rpc_service::ControlResult {
    use raylar_audio_service::AudioControl;
    (&CONTROL).set_enabled(enabled)
}
// Keep restoration scratch out of both the reader and configuration apply frames.
#[inline(never)]
pub fn finalize(
    journal: Journal<L4Flash<'static>>,
    selected: Option<RecordLocation>,
) -> Option<ScheduleView<'static>> {
    JOURNAL
        .init(journal.freeze(selected))
        .schedule(&aardwolf::rpc::registry())
        .expect("validated committed flash schedule")
}

pub fn apply(sd: SdInput<'_>, journal: &mut Journal<L4Flash<'_>>) -> Option<RecordLocation> {
    // Laboratory override must not persist a bench configuration or run the
    // deployment schedule. Leave both SD settings and the flash journal intact.
    if cfg!(any(
        feature = "bench-l4-32k",
        feature = "bench-l4-minute",
        feature = "test-l4-32k-quad"
    )) {
        CHANNELS.store(
            if cfg!(feature = "bench-l4-mic1") {
                1
            } else {
                4
            },
            Relaxed,
        );
        CONTROL.initialize(raylar_audio_service::startup::StartupAudio {
            enabled: true,
            sampling_rate_hz: sample_rate(),
            channel_count: channels(),
        });
        defmt::info!("L4 BENCH override rate={} channels={} enabled=true configuration_preserved=true schedule_disabled=true", crate::SAMPLE_RATE, channels());
        return None;
    }
    let (settings, report) =
        configuration::apply(sd, journal, Capabilities::L4).expect("L4 configuration recovery");
    CONTROL.initialize(settings.audio);
    CHANNELS.store(settings.audio.channel_count, Relaxed);
    SAMPLE_RATE.store(settings.audio.sampling_rate_hz, Relaxed);
    SCHEDULED.store(
        report.snapshot.schedule().is_some_and(|s| s.enabled),
        Relaxed,
    );
    defmt::info!(
        "configuration source={:?} persistence={:?} sd_error={:?} flash_error={:?}",
        defmt::Debug2Format(&report.source),
        defmt::Debug2Format(&report.persistence),
        defmt::Debug2Format(&report.sd_error),
        defmt::Debug2Format(&report.flash_error)
    );
    defmt::info!(
        "L4 configuration rate={} channels={} enabled={} format={:?}",
        settings.audio.sampling_rate_hz,
        settings.audio.channel_count,
        settings.audio.enabled,
        defmt::Debug2Format(&settings.recording.format)
    );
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
    report.record
}

#[embassy_executor::task]
pub async fn scheduler_task(schedule: Option<ScheduleView<'static>>) {
    #[cfg(feature = "scheduler-test-clock")]
    let schedule = {
        let _ = schedule;
        let _ = set_enabled(false);
        Some(aardwolf::outputs::test_schedule_view())
    };
    let settings = Settings::compiled();
    let audio = &CONTROL;
    let recording =
        raylar_audio_recorder_service::rpc::FixedFormatRecording::new(settings.recording.format);
    aardwolf::scheduler::run(
        schedule,
        audio,
        recording,
        || super::TIME.time_state(),
        super::LOGGING.register("Scheduler"),
    )
    .await;
}
