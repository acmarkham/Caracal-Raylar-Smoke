//! Shared startup policy. Configuration parsing/transactions remain in the
//! independent service; hardware/resource constraints are composed here.
use raylar_audio_recorder_service::{
    rpc::{self as recording, RecordingFormat},
    startup::StartupRecording,
};
use raylar_audio_service::{rpc as audio, startup::StartupAudio};
use raylar_config_service::{ConfigurationManager, Error, Result, Setting, Snapshot, Validator};
use raylar_rpc_service::{RpcType, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub audio: StartupAudio,
    pub recording: StartupRecording,
}

impl Settings {
    pub fn compiled() -> Self {
        Self {
            audio: StartupAudio {
                enabled: true,
                sampling_rate_hz: crate::settings::SAMPLE_RATE,
                channel_count: crate::settings::AUDIO_CHANNELS,
            },
            recording: StartupRecording {
                format: RecordingFormat::Flac,
            },
        }
    }
    pub fn snapshot(self) -> Snapshot {
        Snapshot::new(&[
            Setting::new(audio::ENABLED, Value::Bool(self.audio.enabled)),
            Setting::new(
                audio::SAMPLING_RATE,
                Value::U32(self.audio.sampling_rate_hz),
            ),
            Setting::new(audio::CHANNEL_COUNT, Value::U8(self.audio.channel_count)),
            Setting::new(recording::FORMAT, self.recording.format.into_value()),
        ])
        .expect("four unique compiled properties")
    }
    pub fn from_snapshot(snapshot: &Snapshot) -> Result<Self> {
        let Some(Value::Bool(enabled)) = snapshot.get(audio::ENABLED) else {
            return Err(Error::Missing(audio::ENABLED));
        };
        let Some(Value::U32(sampling_rate_hz)) = snapshot.get(audio::SAMPLING_RATE) else {
            return Err(Error::Missing(audio::SAMPLING_RATE));
        };
        let Some(Value::U8(channel_count)) = snapshot.get(audio::CHANNEL_COUNT) else {
            return Err(Error::Missing(audio::CHANNEL_COUNT));
        };
        let format = snapshot
            .get(recording::FORMAT)
            .and_then(RecordingFormat::from_value)
            .ok_or(Error::Missing(recording::FORMAT))?;
        Ok(Self {
            audio: StartupAudio {
                enabled,
                sampling_rate_hz,
                channel_count,
            },
            recording: StartupRecording { format },
        })
    }
    /// Conservative raw-PCM bound, also covering headers/CRCL framing overhead.
    pub fn audio_file_bytes(self) -> u64 {
        u64::from(self.audio.sampling_rate_hz) * u64::from(self.audio.channel_count) * 4 * 61
            + 128 * 1024
    }
}

pub fn manager() -> ConfigurationManager {
    ConfigurationManager::new(Settings::compiled().snapshot())
}

/// The service owners consume these requests before constructing their workers.
/// All assignments still travel through the application's shared RPC registry.
pub fn apply<F: raylar_config_service::persistence::FlashStorage>(
    sd: raylar_config_service::SdInput<'_>,
    journal: &mut raylar_config_service::persistence::Journal<F>,
    capabilities: Capabilities,
) -> Result<(Settings, raylar_config_service::Report)> {
    let mut settings = Settings::compiled();
    let report = {
        let mut context = crate::rpc::Context {
            audio: Some(&mut settings.audio),
            recording: Some(&mut settings.recording),
        };
        manager().boot(
            sd,
            &crate::rpc::registry(),
            &mut context,
            &capabilities,
            journal,
        )?
    };
    debug_assert_eq!(Settings::from_snapshot(&report.snapshot)?, settings);
    Ok((settings, report))
}

#[derive(Clone, Copy)]
pub struct Capabilities {
    pub maximum_channels: u8,
    pub maximum_scalar_rate: u32,
    pub supported_rates: &'static [u32],
    pub fixed_channels: Option<u8>,
    pub fixed_recording_format: Option<RecordingFormat>,
}
impl Capabilities {
    pub const U5: Self = Self {
        maximum_channels: 6,
        maximum_scalar_rate: 96_000,
        supported_rates: &raylar_audio_service::RATES,
        fixed_channels: None,
        fixed_recording_format: Some(RecordingFormat::Flac),
    };
    pub const L4: Self = Self {
        maximum_channels: 4,
        maximum_scalar_rate: 128_000,
        supported_rates: &[16_000, 32_000],
        fixed_channels: None,
        fixed_recording_format: Some(RecordingFormat::Flac),
    };
}
impl Validator for Capabilities {
    fn validate(&self, snapshot: &Snapshot) -> Result<()> {
        let settings = Settings::from_snapshot(snapshot)?;
        raylar_audio_service::startup::validate(
            settings.audio.sampling_rate_hz,
            settings.audio.channel_count,
        )
        .map_err(|_| Error::InvalidValue(audio::SAMPLING_RATE))?;
        if settings.audio.channel_count > self.maximum_channels
            || self
                .fixed_channels
                .is_some_and(|channels| channels != settings.audio.channel_count)
        {
            return Err(Error::Unsupported {
                property: audio::CHANNEL_COUNT,
                code: 1,
            });
        }
        if self
            .fixed_recording_format
            .is_some_and(|format| format != settings.recording.format)
        {
            return Err(Error::Unsupported {
                property: recording::FORMAT,
                code: 4,
            });
        }
        if !self
            .supported_rates
            .contains(&settings.audio.sampling_rate_hz)
            || settings.audio.sampling_rate_hz * u32::from(settings.audio.channel_count)
                > self.maximum_scalar_rate
        {
            return Err(Error::Unsupported {
                property: audio::SAMPLING_RATE,
                code: 2,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn l4_accepts_mono_and_quad_flac_at_16_and_32khz() {
        for channels in [1, 4, 6] {
            for rate in raylar_audio_service::RATES {
                for format in [RecordingFormat::Flac, RecordingFormat::Wav] {
                    let mut settings = Settings::compiled();
                    settings.audio.channel_count = channels;
                    settings.audio.sampling_rate_hz = rate;
                    settings.recording.format = format;
                    assert_eq!(
                        Capabilities::L4.validate(&settings.snapshot()).is_ok(),
                        channels <= 4
                            && matches!(rate, 16_000 | 32_000)
                            && format == RecordingFormat::Flac
                    );
                }
            }
        }
    }
    #[test]
    fn board_capabilities_are_checked_before_any_setter_executes() {
        let mut settings = Settings::compiled();
        settings.audio.sampling_rate_hz = 96_000;
        settings.audio.channel_count = 1;
        assert!(Capabilities::U5.validate(&settings.snapshot()).is_ok());
        assert!(Capabilities::L4.validate(&settings.snapshot()).is_err());
        settings.audio.channel_count = 6;
        assert!(Capabilities::U5.validate(&settings.snapshot()).is_err());
    }

    #[test]
    fn l4_schedule_loads_with_each_startup_audio_profile() {
        let input = include_str!("../../docs/scheduler/l4-minute/config.caracal");
        let registry = crate::rpc::registry();
        let baseline = manager()
            .resolve(input.as_bytes(), &registry, &Capabilities::L4)
            .unwrap();
        let schedule = baseline.schedule().unwrap().encode().unwrap();
        for rate in [16_000, 32_000] {
            for channels in [1, 4] {
                let json = input.replace("16000", &std::format!("{rate}")).replace(
                    "\"channel_count\": 1",
                    &std::format!("\"channel_count\": {channels}"),
                );
                let selected = manager()
                    .resolve(json.as_bytes(), &registry, &Capabilities::L4)
                    .unwrap();
                let settings = Settings::from_snapshot(&selected).unwrap();
                assert_eq!(settings.audio.sampling_rate_hz, rate);
                assert_eq!(settings.audio.channel_count, channels);
                assert!(!settings.audio.enabled);
                assert_eq!(selected.schedule().unwrap().encode().unwrap(), schedule);
            }
        }
    }

    #[test]
    fn u5_rate_channel_matrix_respects_storage_budget() {
        for channels in [1, 4, 6] {
            for rate in raylar_audio_service::RATES {
                let mut settings = Settings::compiled();
                settings.audio.channel_count = channels;
                settings.audio.sampling_rate_hz = rate;
                let supported = match channels {
                    1 => true,
                    4 => rate <= 16_000,
                    6 => rate <= 16_000,
                    _ => unreachable!(),
                };
                assert_eq!(
                    Capabilities::U5.validate(&settings.snapshot()).is_ok(),
                    supported,
                    "rate={rate} channels={channels}"
                );
            }
        }
    }
}
