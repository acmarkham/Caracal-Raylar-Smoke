//! Boot composition only: the configuration service owns parsing and policy.
use aardwolf_common::configuration::{self, Capabilities, Settings};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, watch::Watch};
use raylar_config_service::{
    persistence::Journal, u5::U5Flash, Error, Persistence, SdInput, Source,
};
use raylar_scheduler_service::Schedule;

static SCHEDULE: static_cell::StaticCell<Option<Schedule>> = static_cell::StaticCell::new();

pub fn schedule_enabled() -> bool {
    SETTINGS
        .try_get()
        .is_some_and(|loaded| loaded.schedule_enabled)
}

#[derive(Clone, Copy)]
struct Loaded {
    settings: Settings,
    source: Source,
    persistence: Persistence,
    sd_error: Option<Error>,
    flash_error: Option<Error>,
    schedule_enabled: bool,
}
static SETTINGS: Watch<CriticalSectionRawMutex, Loaded, 1> = Watch::new();

pub fn settings() -> Settings {
    SETTINGS
        .try_get()
        .expect("configuration precedes audio startup")
        .settings
}

pub fn log_result(log: raylar_logging_service::LoggerHandle<'static, 384, 32>) {
    let loaded = SETTINGS
        .try_get()
        .expect("configured before logging starts");
    let _ = raylar_logging_service::info!(log,
        "configuration source={:?} persistence={:?} sd_error={:?} flash_error={:?} rate={} channels={} enabled={} format={:?}",
        loaded.source, loaded.persistence, loaded.sd_error, loaded.flash_error,
        loaded.settings.audio.sampling_rate_hz, loaded.settings.audio.channel_count,
        loaded.settings.audio.enabled, loaded.settings.recording.format);
    let scheduler_log = super::LOGGING.register("Scheduler");
    let _ =
        raylar_logging_service::info!(scheduler_log, "configuration source={:?}", loaded.source);
    if let Some(error) = loaded.sd_error {
        let _ = raylar_logging_service::warn!(
            scheduler_log,
            "SD rejected {:?}; fallback={:?}",
            error,
            loaded.source
        );
    }
    if let Some(error) = loaded.flash_error {
        let _ = raylar_logging_service::warn!(
            scheduler_log,
            "flash rejected {:?}; fallback={:?}",
            error,
            loaded.source
        );
    }
}

pub fn apply(sd: SdInput<'_>, journal: &mut Journal<U5Flash<'_>>) -> Option<Schedule> {
    match configuration::apply(sd, journal, Capabilities::U5) {
        Ok((settings, report)) => {
            defmt::info!("configuration source={:?} persistence={:?} sd_error={:?} flash_error={:?} rate={} channels={} enabled={} format={:?}",
                defmt::Debug2Format(&report.source), defmt::Debug2Format(&report.persistence),
                defmt::Debug2Format(&report.sd_error), defmt::Debug2Format(&report.flash_error),
                settings.audio.sampling_rate_hz, settings.audio.channel_count, settings.audio.enabled,
                defmt::Debug2Format(&settings.recording.format));
            SETTINGS.sender().send(Loaded {
                settings,
                source: report.source,
                persistence: report.persistence,
                sd_error: report.sd_error,
                flash_error: report.flash_error,
                schedule_enabled: report
                    .snapshot
                    .schedule()
                    .is_some_and(|schedule| schedule.enabled),
            });
            report.snapshot.schedule().cloned()
        }
        Err(error) => panic!("configuration recovery failed: {:?}", error),
    }
}

pub async fn load(
    backend: &mut super::common::BoardStorageBackend,
    journal: &mut Journal<U5Flash<'_>>,
) -> Option<&'static Schedule> {
    let mut bytes = [0; raylar_config_service::MAX_CONFIG_BYTES];
    let input = match backend
        .inner_mut()
        .read_file_bounded(raylar_config_service::CONFIG_PATH, &mut bytes)
        .await
    {
        Ok(Some(length)) => SdInput::File(&bytes[..length]),
        Ok(None) => SdInput::Missing,
        Err(error) => {
            defmt::warn!("configuration SD read failed {:?}", error);
            SdInput::Failed(raylar_config_service::Error::SdRead)
        }
    };
    SCHEDULE.init(apply(input, journal)).as_ref()
}
