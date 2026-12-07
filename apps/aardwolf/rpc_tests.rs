use super::*;
use raylar_audio_recorder_service::rpc::RecordingFormat;
use raylar_audio_service::FixedFormatAudio;
use raylar_audiosource::AudioFormat;
use raylar_rpc_service::{ControlError, ControlResult, Error, RpcType, Type};

#[derive(Default)]
struct Backend {
    calls: usize,
    enabled: bool,
    rate: u32,
    channels: u8,
    format: Option<RecordingFormat>,
    error: Option<ControlError>,
}

impl AudioControl for Backend {
    fn set_enabled(&mut self, enabled: bool) -> ControlResult {
        self.calls += 1;
        if let Some(error) = self.error {
            return Err(error);
        }
        self.enabled = enabled;
        Ok(())
    }
    fn set_sampling_rate(&mut self, rate: u32) -> ControlResult {
        self.calls += 1;
        self.rate = rate;
        Ok(())
    }
    fn set_channel_count(&mut self, channels: u8) -> ControlResult {
        self.calls += 1;
        self.channels = channels;
        Ok(())
    }
}

impl RecordingControl for Backend {
    fn set_format(&mut self, format: RecordingFormat) -> ControlResult {
        self.calls += 1;
        if let Some(error) = self.error {
            return Err(error);
        }
        self.format = Some(format);
        Ok(())
    }
}

#[test]
fn global_registry_dispatches_every_service_command_with_borrowed_controls() {
    let mut audio = Backend::default();
    let mut recording = Backend::default();
    assert_eq!(registry().commands().count(), 7);
    assert_eq!(
        registry()
            .resolve("audio.set_sampling_rate")
            .unwrap()
            .arguments,
        &[Type::U32]
    );
    assert_eq!(
        registry()
            .resolve("recording.set_format")
            .unwrap()
            .arguments,
        &[RecordingFormat::TYPE]
    );
    {
        let mut context = Context {
            audio: Some(&mut audio),
            recording: Some(&mut recording),
        };
        assert_eq!(
            invoke("audio.set_enabled", &[Value::Bool(true)], &mut context),
            Ok(Value::Unit)
        );
        for rate in [2_000, 4_000, 8_000, 16_000, 32_000, 48_000, 96_000] {
            assert_eq!(
                invoke("audio.set_sampling_rate", &[Value::U32(rate)], &mut context),
                Ok(Value::Unit)
            );
        }
        for channels in [1, 4, 6] {
            assert_eq!(
                invoke(
                    "audio.set_channel_count",
                    &[Value::U8(channels)],
                    &mut context
                ),
                Ok(Value::Unit)
            );
        }
        for format in [RecordingFormat::Wav, RecordingFormat::Flac] {
            assert_eq!(
                invoke("recording.set_format", &[format.into_value()], &mut context),
                Ok(Value::Unit)
            );
        }
    }
    assert!(audio.enabled);
    assert_eq!((audio.rate, audio.channels, audio.calls), (96_000, 6, 11));
    assert_eq!(recording.format, Some(RecordingFormat::Flac));
}

#[test]
fn invalid_values_and_enum_types_never_reach_services() {
    let mut audio = Backend::default();
    let mut recording = Backend::default();
    {
        let mut context = Context {
            audio: Some(&mut audio),
            recording: Some(&mut recording),
        };
        for rate in [0, 16, 44_100, u32::MAX] {
            assert_eq!(
                invoke("audio.set_sampling_rate", &[Value::U32(rate)], &mut context),
                Err(Error::InvalidArgumentValue { index: 0 })
            );
        }
        for channels in [0, 2, 5, 255] {
            assert_eq!(
                invoke(
                    "audio.set_channel_count",
                    &[Value::U8(channels)],
                    &mut context
                ),
                Err(Error::InvalidArgumentValue { index: 0 })
            );
        }
        assert_eq!(
            invoke(
                "recording.set_format",
                &[Value::Enum {
                    kind: "recording.Format",
                    value: 2
                }],
                &mut context
            ),
            Err(Error::InvalidArgumentValue { index: 0 })
        );
        for value in [
            Value::U32(1),
            Value::Enum {
                kind: "other.Format",
                value: 1,
            },
        ] {
            assert!(matches!(
                invoke("recording.set_format", &[value], &mut context),
                Err(Error::InvalidArgumentType { index: 0, .. })
            ));
        }
    }
    assert_eq!(audio.calls + recording.calls, 0);
}

#[test]
fn unavailable_controls_and_backend_errors_are_preserved() {
    for command in registry()
        .commands()
        .filter(|command| matches!(command.service, "audio" | "recording"))
    {
        let value = match command.name {
            "audio.set_enabled" => Value::Bool(true),
            "audio.set_sampling_rate" => Value::U32(16_000),
            "audio.set_channel_count" => Value::U8(1),
            _ => RecordingFormat::Wav.into_value(),
        };
        assert_eq!(
            invoke(command.name, &[value], &mut Context::default()),
            Err(Error::ServiceUnavailable {
                service: command.service
            })
        );
    }
    for error in [
        ControlError::Unavailable,
        ControlError::InvalidValue,
        ControlError::UnsupportedValue,
        ControlError::Failed(42),
    ] {
        let mut backend = Backend {
            error: Some(error),
            ..Backend::default()
        };
        assert_eq!(
            invoke(
                "audio.set_enabled",
                &[Value::Bool(true)],
                &mut Context {
                    audio: Some(&mut backend),
                    recording: None
                }
            ),
            Err(error.at("audio", 0))
        );
        assert!(!backend.enabled);
        assert_eq!(
            invoke(
                "recording.set_format",
                &[RecordingFormat::Flac.into_value()],
                &mut Context {
                    audio: None,
                    recording: Some(&mut backend)
                }
            ),
            Err(error.at("recording", 0))
        );
        assert_eq!(backend.format, None);
    }
}

#[test]
fn fixed_pipeline_applies_enable_and_reports_unsupported_format_changes() {
    let mut enabled = false;
    {
        let mut audio = FixedFormatAudio::new(AudioFormat::new(16_000, 4, 1_000_000), |value| {
            enabled = value;
            Ok(())
        });
        let mut context = Context {
            audio: Some(&mut audio),
            recording: None,
        };
        for value in [false, true] {
            assert_eq!(
                invoke("audio.set_enabled", &[Value::Bool(value)], &mut context),
                Ok(Value::Unit)
            );
        }
        assert_eq!(
            invoke(
                "audio.set_sampling_rate",
                &[Value::U32(16_000)],
                &mut context
            ),
            Ok(Value::Unit)
        );
        assert_eq!(
            invoke("audio.set_channel_count", &[Value::U8(4)], &mut context),
            Ok(Value::Unit)
        );
        assert_eq!(
            invoke(
                "audio.set_sampling_rate",
                &[Value::U32(48_000)],
                &mut context
            ),
            Err(Error::UnsupportedValue { index: 0 })
        );
        assert_eq!(
            invoke("audio.set_channel_count", &[Value::U8(1)], &mut context),
            Err(Error::UnsupportedValue { index: 0 })
        );
    }
    assert!(enabled);
}

#[test]
fn l4_minute_sd_config_gates_on_gps_and_dispatches_recording_across_hour_wrap() {
    use crate::configuration::{manager, Capabilities, Settings};
    use raylar_scheduler_service::{Event, ScheduleView, Scheduler};
    use raylar_time_service::UtcTimestamp;
    let snapshot = manager()
        .resolve(
            include_bytes!("../../docs/scheduler/l4-minute/config.caracal"),
            &registry(),
            &Capabilities::L4,
        )
        .unwrap();
    let settings = Settings::from_snapshot(&snapshot).unwrap();
    assert_eq!(
        (
            settings.audio.sampling_rate_hz,
            settings.audio.channel_count
        ),
        (16_000, 1)
    );
    assert!(!settings.audio.enabled);
    assert_eq!(settings.recording.format, RecordingFormat::Flac);
    let bytes = snapshot.schedule().unwrap().encode().unwrap();
    let schedule = ScheduleView::new(&bytes, &registry()).unwrap();
    let mut observe = |event| assert!(!matches!(event, Event::RpcFault { .. } | Event::Stopped(_)));
    let mut scheduler = Scheduler::new(Some(schedule), &registry(), &mut observe).unwrap();
    let mut audio = Backend::default();
    scheduler
        .poll(
            Some(UtcTimestamp::from_micros(0)),
            false,
            &registry(),
            &mut Context {
                audio: Some(&mut audio),
                recording: None,
            },
            &mut observe,
        )
        .unwrap();
    assert_eq!(audio.calls, 0);
    for minute in 58..64 {
        scheduler
            .poll(
                Some(UtcTimestamp::from_micros(minute * 60_000_000)),
                true,
                &registry(),
                &mut Context {
                    audio: Some(&mut audio),
                    recording: None,
                },
                &mut observe,
            )
            .unwrap();
        assert_eq!(audio.enabled, minute % 2 == 0);
    }
    assert_eq!(audio.calls, 6);
}

#[test]
fn dynamic_schedule_queues_each_profile_for_both_boards_across_hour_wrap() {
    use crate::{
        audio_control::ScheduledAudio,
        configuration::{manager, Capabilities, Settings},
    };
    use raylar_scheduler_service::{Event, ScheduleView, Scheduler};
    use raylar_time_service::UtcTimestamp;
    for capabilities in [Capabilities::L4, Capabilities::U5] {
        let snapshot = manager()
            .resolve(
                include_bytes!("../../docs/scheduler/dynamic-audio/config.caracal"),
                &registry(),
                &capabilities,
            )
            .unwrap();
        let state = ScheduledAudio::new(capabilities, 16_000, 1);
        state.initialize(Settings::from_snapshot(&snapshot).unwrap().audio);
        let mut audio = &state;
        let bytes = snapshot.schedule().unwrap().encode().unwrap();
        let schedule = ScheduleView::new(&bytes, &registry()).unwrap();
        let mut observe =
            |event| assert!(!matches!(event, Event::RpcFault { .. } | Event::Stopped(_)));
        let mut scheduler = Scheduler::new(Some(schedule), &registry(), &mut observe).unwrap();
        let mut context = Context {
            audio: Some(&mut audio),
            recording: None,
        };
        scheduler
            .poll(
                Some(UtcTimestamp::from_micros(0)),
                false,
                &registry(),
                &mut context,
                &mut observe,
            )
            .unwrap();
        assert_eq!(state.request().revision, 0); // Real GPS gate remains in force.
        for slot in 238..247 {
            let before = state.request();
            let utc = Some(UtcTimestamp::from_micros(slot * 15_000_000));
            scheduler
                .poll(utc, true, &registry(), &mut context, &mut observe)
                .unwrap();
            let after = state.request();
            assert_ne!(after.revision, before.revision);
            match slot % 4 {
                0 => assert_eq!(
                    (after.enabled, after.rate, after.channels),
                    (true, 32_000, 1)
                ),
                1 => assert_eq!(
                    (after.enabled, after.rate, after.channels),
                    (true, 16_000, 4)
                ),
                2 => assert_eq!(
                    (after.enabled, after.rate, after.channels),
                    (true, 32_000, 1)
                ),
                _ => assert!(!after.enabled),
            }
            scheduler
                .poll(utc, true, &registry(), &mut context, &mut observe)
                .unwrap();
            assert_eq!(state.request(), after); // Polling within a slot is a no-op.
        }
    }
}
