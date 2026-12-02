//! One startup-loaded schedule and the application's shared RPC registry.
use raylar_audio_recorder_service::rpc::FixedFormatRecording;
use raylar_audio_service::FixedFormatAudio;
use raylar_logging_service::LoggerHandle;

#[embassy_executor::task]
pub async fn task(
    schedule: Option<&'static raylar_scheduler_service::Schedule>,
    log: LoggerHandle<'static, 384, 32>,
) {
    #[cfg(feature = "scheduler-test-clock")]
    let schedule = {
        static FIXTURE: static_cell::StaticCell<raylar_scheduler_service::Schedule> =
            static_cell::StaticCell::new();
        let _ = schedule;
        let _ = super::audio::set_enabled(false);
        defmt::warn!(
            "SCHEDULER TEST: temporary LED/beeper fixture selected; stored configuration retained"
        );
        Some(&*FIXTURE.init(aardwolf_common::outputs::test_schedule()))
    };
    let settings = super::configuration::settings();
    let audio = FixedFormatAudio::new(
        raylar_audiosource::AudioFormat::new(
            settings.audio.sampling_rate_hz,
            settings.audio.channel_count,
            1_000_000,
        ),
        super::audio::set_enabled,
    );
    let recording = FixedFormatRecording::new(settings.recording.format);
    aardwolf_common::scheduler::run(
        schedule,
        audio,
        recording,
        || super::common::TIME_RESOURCES.time_state(),
        log,
    )
    .await;
}
