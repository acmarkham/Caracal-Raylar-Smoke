//! Boot composition only: the configuration service owns parsing and policy.
use aardwolf_common::configuration::{self, Capabilities, Settings};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, watch::Watch};
use raylar_config_service::{
    persistence::Journal, u5::U5Flash, Error, Persistence, SdInput, Source,
};

#[derive(Clone, Copy)]
struct Loaded {
    settings: Settings,
    source: Source,
    persistence: Persistence,
    sd_error: Option<Error>,
    flash_error: Option<Error>,
}
static SETTINGS: Watch<CriticalSectionRawMutex, Loaded, 1> = Watch::new();

pub fn settings() -> Settings {
    SETTINGS
        .try_get()
        .expect("configuration precedes audio startup")
        .settings
}

pub fn audio_enabled() -> bool {
    SETTINGS
        .try_get()
        .is_some_and(|loaded| loaded.settings.audio.enabled)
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
}

pub fn apply(sd: SdInput<'_>, journal: &mut Journal<U5Flash<'_>>) {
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
            });
        }
        Err(error) => panic!("configuration recovery failed: {:?}", error),
    }
}

pub async fn load(
    backend: &mut super::common::BoardStorageBackend,
    journal: &mut Journal<U5Flash<'_>>,
) {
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
    apply(input, journal);
}
