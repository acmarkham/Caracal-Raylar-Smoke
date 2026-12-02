use super::*;
use persistence::{FlashStorage, Journal, RECORD_BYTES};
use raylar_audio_recorder_service::{
    rpc::{self as recording, RecordingControl, RecordingFormat},
    startup::StartupRecording,
};
use raylar_audio_service::{rpc as audio, startup::StartupAudio, AudioControl};
use raylar_rpc_service::{Command, ControlError, ControlResult, Registry, RpcType, Type, Value};
use std::{vec, vec::Vec};

#[derive(Clone)]
struct Flash {
    bytes: [u8; RECORD_BYTES * 2],
    budget: Option<usize>,
    erases: usize,
    writes: usize,
    read_error: bool,
}
impl Default for Flash {
    fn default() -> Self {
        Self {
            bytes: [255; RECORD_BYTES * 2],
            budget: None,
            erases: 0,
            writes: 0,
            read_error: false,
        }
    }
}
impl Flash {
    fn mutate(&mut self) -> core::result::Result<(), persistence::Error> {
        if let Some(left) = &mut self.budget {
            if *left == 0 {
                return Err(persistence::Error::Io);
            }
            *left -= 1;
        }
        Ok(())
    }
}
impl FlashStorage for Flash {
    fn read(
        &mut self,
        slot: usize,
        offset: usize,
        output: &mut [u8],
    ) -> core::result::Result<(), persistence::Error> {
        if self.read_error {
            return Err(persistence::Error::Io);
        }
        output.copy_from_slice(&self.bytes[slot * RECORD_BYTES + offset..][..output.len()]);
        Ok(())
    }
    fn erase(&mut self, slot: usize) -> core::result::Result<(), persistence::Error> {
        self.mutate()?;
        self.erases += 1;
        self.bytes[slot * RECORD_BYTES..][..RECORD_BYTES].fill(255);
        Ok(())
    }
    fn write(
        &mut self,
        slot: usize,
        offset: usize,
        input: &[u8],
    ) -> core::result::Result<(), persistence::Error> {
        assert_eq!(offset % 16, 0);
        assert_eq!(input.len() % 16, 0);
        for (block, bytes) in input.chunks(16).enumerate() {
            self.mutate()?;
            self.writes += 1;
            for (old, &new) in self.bytes[slot * RECORD_BYTES + offset + block * 16..][..16]
                .iter_mut()
                .zip(bytes)
            {
                assert_eq!(*old & new, new);
                *old &= new;
            }
        }
        Ok(())
    }
}

impl persistence::MappedFlashStorage for Flash {
    fn mapped_slot(&self, slot: usize) -> core::result::Result<&[u8], persistence::Error> {
        self.bytes
            .get(slot * RECORD_BYTES..(slot + 1) * RECORD_BYTES)
            .ok_or(persistence::Error::Capacity)
    }
}

struct Target {
    audio: StartupAudio,
    recording: StartupRecording,
    calls: Vec<&'static str>,
    fail_once: Option<&'static str>,
    fail_always: bool,
}
impl Default for Target {
    fn default() -> Self {
        Self {
            audio: StartupAudio {
                enabled: false,
                sampling_rate_hz: 8_000,
                channel_count: 1,
            },
            recording: StartupRecording {
                format: RecordingFormat::Wav,
            },
            calls: Vec::new(),
            fail_once: None,
            fail_always: false,
        }
    }
}
impl Target {
    fn call(&mut self, name: &'static str) -> ControlResult {
        self.calls.push(name);
        if self.fail_once == Some(name) {
            self.fail_once = None;
            return Err(ControlError::Failed(42));
        }
        if self.fail_always && name == "format" {
            return Err(ControlError::Unavailable);
        }
        Ok(())
    }
}
impl AudioControl for Target {
    fn set_enabled(&mut self, enabled: bool) -> ControlResult {
        self.call(if enabled { "enable" } else { "disable" })?;
        self.audio.set_enabled(enabled)
    }
    fn set_sampling_rate(&mut self, rate: u32) -> ControlResult {
        self.call("rate")?;
        self.audio.set_sampling_rate(rate)
    }
    fn set_channel_count(&mut self, count: u8) -> ControlResult {
        self.call("channels")?;
        self.audio.set_channel_count(count)
    }
}
impl RecordingControl for Target {
    fn set_format(&mut self, format: RecordingFormat) -> ControlResult {
        self.call("format")?;
        self.recording.set_format(format)
    }
}
impl audio::Context for Target {
    fn audio(&mut self) -> Option<&mut (dyn AudioControl + '_)> {
        Some(self)
    }
}
impl recording::Context for Target {
    fn recording(&mut self) -> Option<&mut (dyn RecordingControl + '_)> {
        Some(self)
    }
}
const REGISTRY: Registry<'_, Target> = Registry::new(&[
    &audio::Commands::COMMANDS,
    &recording::Commands::COMMANDS,
    &[Command::new(
        "system.reboot",
        "system",
        &[],
        Type::Unit,
        |_, _| panic!("unsafe RPC executed"),
    )],
]);

fn snapshot(rate: u32, channels: u8, format: RecordingFormat) -> Snapshot {
    Snapshot::new(&[
        Setting::new(audio::ENABLED, Value::Bool(true)),
        Setting::new(audio::SAMPLING_RATE, Value::U32(rate)),
        Setting::new(audio::CHANNEL_COUNT, Value::U8(channels)),
        Setting::new(recording::FORMAT, format.into_value()),
    ])
    .unwrap()
}
fn manager() -> ConfigurationManager {
    ConfigurationManager::new(snapshot(8_000, 1, RecordingFormat::Wav))
}
fn validate(snapshot: &Snapshot) -> Result<()> {
    let Some(Value::U32(rate)) = snapshot.get(audio::SAMPLING_RATE) else {
        return Err(Error::Missing(audio::SAMPLING_RATE));
    };
    let Some(Value::U8(channels)) = snapshot.get(audio::CHANNEL_COUNT) else {
        return Err(Error::Missing(audio::CHANNEL_COUNT));
    };
    raylar_audio_service::startup::validate(rate, channels)
        .map_err(|_| Error::InvalidValue(audio::SAMPLING_RATE))?;
    if rate > 32_000 && channels != 1 {
        return Err(Error::Unsupported {
            property: audio::CHANNEL_COUNT,
            code: 1,
        });
    }
    Ok(())
}
fn boot(input: SdInput<'_>, journal: &mut Journal<Flash>, target: &mut Target) -> Report {
    manager()
        .boot(input, &REGISTRY, target, &validate, journal)
        .unwrap()
}

#[test]
fn defaults_are_complete_and_applied_in_dependency_order() {
    let mut journal = Journal::new(Flash::default());
    let mut target = Target::default();
    let report = boot(SdInput::Missing, &mut journal, &mut target);
    assert_eq!(report.source, Source::Defaults);
    assert_eq!(&report.snapshot, manager().defaults());
    assert_eq!(
        target.calls,
        ["disable", "rate", "channels", "format", "enable"]
    );
    assert_eq!(journal.storage_mut().erases, 0);
}

#[test]
fn partial_sd_replaces_flash_and_uses_only_firmware_defaults() {
    let mut journal = Journal::new(Flash::default());
    journal
        .persist(&snapshot(16_000, 6, RecordingFormat::Flac).encode().unwrap())
        .unwrap();
    let mut target = Target::default();
    let report = boot(
        SdInput::File(br#"{"schema_version":1,"audio":{"sampling_rate_hz":32000}}"#),
        &mut journal,
        &mut target,
    );
    assert_eq!(report.source, Source::SdCard);
    assert_eq!(report.snapshot, snapshot(32_000, 1, RecordingFormat::Wav));
    assert_eq!(report.persistence, Persistence::Committed { generation: 2 });
    let restored = boot(SdInput::Missing, &mut journal, &mut Target::default());
    assert_eq!(restored.source, Source::Flash);
    assert_eq!(restored.snapshot, report.snapshot);
}

#[test]
fn repeated_equivalent_files_do_not_wear_flash_and_property_order_does_not_matter() {
    let mut journal = Journal::new(Flash::default());
    let first = br#"{"schema_version":1,"recording":{"format":"flac"},"audio":{"enabled":false,"sampling_rate_hz":96000}}"#;
    let report = boot(SdInput::File(first), &mut journal, &mut Target::default());
    assert_eq!(report.persistence, Persistence::Committed { generation: 1 });
    let erases = journal.storage_mut().erases;
    let second = br#"{"audio":{"sampling_rate_hz":96000,"enabled":false},"schema_version":1,"recording":{"format":"flac"}}"#;
    assert_eq!(
        boot(SdInput::File(second), &mut journal, &mut Target::default()).persistence,
        Persistence::Unchanged { generation: 1 }
    );
    assert_eq!(journal.storage_mut().erases, erases);
}

#[test]
fn explicit_calls_share_the_transaction_and_only_safe_setters_are_accepted() {
    let document = br#"{"schema_version":1,"rpc_calls":[{"rpc":"audio.set_sampling_rate(48000)"},{"rpc":"recording.set_format(\"flac\")"},{"rpc":"audio.set_enabled(false)"}]}"#;
    let candidate = manager().resolve(document, &REGISTRY, &validate).unwrap();
    assert_eq!(
        candidate.get(audio::SAMPLING_RATE),
        Some(Value::U32(48_000))
    );
    assert_eq!(candidate.get(audio::ENABLED), Some(Value::Bool(false)));
    for expression in [
        "system.reboot()",
        "missing.set(1)",
        "audio.set_enabled(true);system.reboot()",
        "audio.set_enabled(1)",
        "audio.set_sampling_rate(1+2)",
    ] {
        let document =
            std::format!("{{\"schema_version\":1,\"rpc_calls\":[{{\"rpc\":{expression:?}}}]}}");
        assert!(manager()
            .resolve(document.as_bytes(), &REGISTRY, &validate)
            .is_err());
    }
}

#[test]
fn invalid_json_types_schema_unknown_fields_and_conflicts_are_rejected_before_apply() {
    let cases: &[&[u8]] = &[
        b"", b"null", b"{}", b"{\"schema_version\":2}",
        br#"{"schema_version":1,"radio":{}}"#, br#"{"schema_version":1,"audio":{"unknown":true}}"#,
        br#"{"schema_version":1,"audio":{"enabled":"true"}}"#,
        br#"{"schema_version":1,"audio":{"channel_count":256}}"#,
        br#"{"schema_version":1,"audio":{"sampling_rate_hz":4294967296}}"#,
        br#"{"schema_version":1,"audio":{"sampling_rate_hz":0}}"#,
        br#"{"schema_version":1,"audio":{"sampling_rate_hz":4e3}}"#,
        br#"{"schema_version":1,"audio":{"sampling_rate_hz":04000}}"#,
        br#"{"schema_version":1,"recording":{"format":"mp3"}}"#,
        br#"{"schema_version":1,"audio":{"enabled":true,"enabled":true}}"#,
        br#"{"schema_version":1,"audio":{},"audio":{}}"#,
        br#"{"schema_version":1,"schema_version":1}"#,
        br#"{"schema_version":1,"audio":{"enabled":true},"rpc_calls":[{"rpc":"audio.set_enabled(false)"}]}"#,
        br#"{"schema_version":1,"rpc_calls":[{"rpc":"audio.set_enabled(true)","other":1}]}"#,
        br#"{"schema_version":1,}"#, br#"{"schema_version":1} garbage"#,
    ];
    for document in cases {
        assert!(
            manager().resolve(document, &REGISTRY, &validate).is_err(),
            "accepted {:?}",
            std::str::from_utf8(document)
        );
        let mut journal = Journal::new(Flash::default());
        let mut target = Target::default();
        let report = boot(SdInput::File(document), &mut journal, &mut target);
        assert_eq!(report.source, Source::Defaults);
        assert!(report.sd_error.is_some());
        assert_eq!(
            target.calls,
            ["disable", "rate", "channels", "format", "enable"]
        );
        assert_eq!(journal.storage_mut().erases, 0);
    }
}

#[test]
fn json_escapes_are_decoded_and_input_is_bounded() {
    let document = br#"{"schema_version":1,"aud\u0069o":{"enabled":false},"recording":{"format":"fl\u0061c"}}"#;
    let candidate = manager().resolve(document, &REGISTRY, &validate).unwrap();
    assert_eq!(
        candidate.get(recording::FORMAT),
        Some(RecordingFormat::Flac.into_value())
    );
    for document in [
        br#"{"schema_version":1,"recording":{"format":"\uD800"}}"#.as_slice(),
        &[0xff],
        &vec![b' '; MAX_CONFIG_BYTES + 1],
    ] {
        assert!(manager().resolve(document, &REGISTRY, &validate).is_err());
    }
}

#[test]
fn hardware_and_cross_service_rejection_restore_saved_configuration_without_writing() {
    let mut journal = Journal::new(Flash::default());
    let saved = snapshot(16_000, 6, RecordingFormat::Flac);
    journal.persist(&saved.encode().unwrap()).unwrap();
    let erases = journal.storage_mut().erases;
    let report = boot(
        SdInput::File(
            br#"{"schema_version":1,"audio":{"sampling_rate_hz":96000,"channel_count":6}}"#,
        ),
        &mut journal,
        &mut Target::default(),
    );
    assert_eq!(report.source, Source::Flash);
    assert!(report.sd_error.is_some());
    assert_eq!(report.snapshot, saved);
    assert_eq!(journal.storage_mut().erases, erases);
}

#[test]
fn partial_application_failure_rolls_back_through_rpc() {
    let mut journal = Journal::new(Flash::default());
    let saved = snapshot(16_000, 4, RecordingFormat::Flac);
    journal.persist(&saved.encode().unwrap()).unwrap();
    let mut target = Target {
        fail_once: Some("format"),
        ..Target::default()
    };
    let report = boot(
        SdInput::File(br#"{"schema_version":1,"audio":{"sampling_rate_hz":32000}}"#),
        &mut journal,
        &mut target,
    );
    assert_eq!(report.source, Source::Flash);
    assert!(matches!(report.sd_error, Some(Error::Rpc { .. })));
    assert_eq!(target.audio.sampling_rate_hz, 16_000);
    assert_eq!(target.audio.channel_count, 4);
    assert_eq!(target.recording.format, RecordingFormat::Flac);
    assert!(target.audio.enabled);
    assert_eq!(journal.latest().unwrap().unwrap().generation, 1);
}

#[test]
fn persistence_failure_is_not_reported_as_committed_and_restores_previous_state() {
    let mut journal = Journal::new(Flash::default());
    let saved = snapshot(16_000, 1, RecordingFormat::Flac);
    journal.persist(&saved.encode().unwrap()).unwrap();
    journal.storage_mut().budget = Some(2);
    let mut target = Target::default();
    let report = boot(
        SdInput::File(br#"{"schema_version":1,"audio":{"sampling_rate_hz":48000}}"#),
        &mut journal,
        &mut target,
    );
    assert_eq!(report.source, Source::Flash);
    assert_eq!(report.persistence, Persistence::NotRequested);
    assert!(matches!(report.sd_error, Some(Error::Persistence(_))));
    assert_eq!(report.snapshot, saved);
    assert_eq!(target.audio.sampling_rate_hz, 16_000);
}

#[test]
fn failed_recovery_leaves_audio_quiesced_and_returns_an_error() {
    let mut journal = Journal::new(Flash::default());
    let mut target = Target {
        fail_always: true,
        ..Target::default()
    };
    assert_eq!(
        manager()
            .boot(
                SdInput::Missing,
                &REGISTRY,
                &mut target,
                &validate,
                &mut journal
            )
            .unwrap_err(),
        Error::RecoveryFailed
    );
    assert!(!target.audio.enabled);
}

#[test]
fn every_interrupted_flash_granule_preserves_an_old_or_fully_committed_record() {
    let mut initial = Journal::new(Flash::default());
    initial.persist(b"old").unwrap();
    for cut in 0..=65 {
        let mut media = initial.storage_mut().clone();
        media.budget = Some(cut);
        let mut journal = Journal::new(media);
        let outcome = journal.persist(b"new");
        let recovered = journal.latest().unwrap().unwrap();
        if outcome.is_ok() {
            assert_eq!(recovered.payload.as_slice(), b"new");
        } else {
            assert_eq!(recovered.payload.as_slice(), b"old", "cut at {cut}");
        }
    }
}

#[test]
fn crc_metadata_and_commit_corruption_fall_back_to_the_other_slot() {
    let mut journal = Journal::new(Flash::default());
    journal.persist(b"old").unwrap();
    journal.persist(b"new").unwrap();
    let valid = journal.into_inner();
    for offset in 0..RECORD_BYTES {
        let mut media = valid.clone();
        media.bytes[RECORD_BYTES + offset] ^= 1;
        assert_eq!(
            Journal::new(media)
                .latest()
                .unwrap()
                .unwrap()
                .payload
                .as_slice(),
            b"old",
            "offset {offset}"
        );
    }
}

#[test]
fn snapshots_are_self_contained_and_unknown_incomplete_or_trailing_records_are_rejected() {
    let original = snapshot(48_000, 1, RecordingFormat::Flac);
    let encoded = original.encode().unwrap();
    assert_eq!(Snapshot::decode(&encoded, &REGISTRY).unwrap(), original);
    for length in 0..encoded.len() {
        assert!(Snapshot::decode(&encoded[..length], &REGISTRY).is_err());
    }
    let mut trailing = encoded.clone();
    trailing.push(0).unwrap();
    assert!(Snapshot::decode(&trailing, &REGISTRY).is_err());
    let mut wrong = encoded.clone();
    wrong[2] = b'X';
    assert!(Snapshot::decode(&wrong, &REGISTRY).is_err());
}

#[test]
fn unreadable_flash_is_not_treated_as_an_empty_writable_slot() {
    let mut journal = Journal::new(Flash {
        read_error: true,
        ..Flash::default()
    });
    assert_eq!(journal.persist(b"new"), Err(persistence::Error::Io));
    assert_eq!(journal.storage_mut().erases, 0);
    let report = boot(
        SdInput::Failed(Error::SdRead),
        &mut journal,
        &mut Target::default(),
    );
    assert_eq!(report.source, Source::Defaults);
    assert!(report.flash_error.is_some());
    assert!(report.sd_error.is_some());
}

#[test]
fn service_argument_validation_is_available_without_entering_a_handler() {
    let unchecked_board = |_: &Snapshot| Ok(());
    assert_eq!(
        manager().resolve(
            br#"{"schema_version":1,"audio":{"sampling_rate_hz":123}}"#,
            &REGISTRY,
            &unchecked_board
        ),
        Err(Error::InvalidValue(audio::SAMPLING_RATE))
    );
    assert_eq!(
        manager().resolve(
            br#"{"schema_version":1,"rpc_calls":[{"rpc":"audio.set_channel_count(2)"}]}"#,
            &REGISTRY,
            &unchecked_board
        ),
        Err(Error::InvalidValue(audio::CHANNEL_COUNT))
    );
    assert!(snapshot(123, 1, RecordingFormat::Wav)
        .plan(&REGISTRY)
        .is_err());
}

const SCHEDULED: &[u8] = br#"{
    "schema_version": 1,
    "schedule": {
        "version": 12, "enabled": true, "repeat": "hourly", "slots_per_period": 4,
        "states": {
            "0": {"entry_rpc": ["audio.set_enabled(false)"]},
            "1": {"entry_rpc": ["system.reboot()"], "exit_rpc": ["audio.set_enabled(false)"]}
        },
        "slots": [0, 1, 1, 0]
    }
}"#;

#[test]
fn schedules_are_validated_and_persisted_without_executing_scheduled_commands() {
    // system.reboot panics in the fixture registry if configuration invokes it.
    let mut journal = Journal::new(Flash::default());
    let mut target = Target::default();
    let report = boot(SdInput::File(SCHEDULED), &mut journal, &mut target);
    assert_eq!(report.source, Source::SdCard);
    assert_eq!(
        target.calls,
        ["disable", "rate", "channels", "format", "enable"]
    );
    let schedule = report.snapshot.schedule().unwrap();
    assert_eq!(schedule.revision, 12);
    assert!(schedule.enabled);
    let reboot = boot(SdInput::Missing, &mut journal, &mut Target::default());
    assert_eq!(reboot.source, Source::Flash);
    assert_eq!(reboot.snapshot, report.snapshot);
    let replacement = boot(
        SdInput::File(br#"{"schema_version":1}"#),
        &mut journal,
        &mut Target::default(),
    );
    assert!(replacement.snapshot.schedule().is_none());
    assert!(boot(SdInput::Missing, &mut journal, &mut Target::default())
        .snapshot
        .schedule()
        .is_none());
}

#[test]
fn schedule_canonicalization_ignores_json_order_and_rpc_literal_whitespace() {
    let first = manager().resolve(SCHEDULED, &REGISTRY, &validate).unwrap();
    let second = manager()
        .resolve(
            br#"{
        "schedule": {"slots": [0,1,1,0], "states": {
            "1": {"exit_rpc": ["audio.set_enabled( false )"], "entry_rpc": ["system.reboot( )"]},
            "0": {"entry_rpc": ["audio.set_enabled( false )"]}},
            "slots_per_period":4, "repeat":"hourly", "enabled":true, "revision":12},
        "schema_version":1
    }"#,
            &REGISTRY,
            &validate,
        )
        .unwrap();
    assert_eq!(first.encode(), second.encode());
    let checksum = first.schedule().unwrap().checksum().unwrap();
    let with_checksum = std::str::from_utf8(SCHEDULED).unwrap().replace(
        "\"version\": 12",
        &std::format!("\"version\": 12, \"checksum_crc32\": \"0x{checksum:08X}\""),
    );
    assert_eq!(
        manager()
            .resolve(with_checksum.as_bytes(), &REGISTRY, &validate)
            .unwrap(),
        first
    );
    let wrong_checksum = with_checksum.replace(
        &std::format!("0x{checksum:08X}"),
        &std::format!("0x{:08X}", checksum ^ 1),
    );
    assert!(manager()
        .resolve(wrong_checksum.as_bytes(), &REGISTRY, &validate)
        .is_err());
}

#[test]
fn invalid_schedules_preserve_the_committed_schedule_and_never_run_their_chains() {
    let mut initial = Journal::new(Flash::default());
    let saved = boot(
        SdInput::File(SCHEDULED),
        &mut initial,
        &mut Target::default(),
    )
    .snapshot;
    for schedule in [
        r#"{"enabled":true,"repeat":"hourly","slots_per_period":1,"states":{"0":{}},"slots":[0],"format_version":2}"#,
        r#"{"enabled":true,"repeat":"fortnightly","slots_per_period":1,"states":{"0":{}},"slots":[0]}"#,
        r#"{"enabled":true,"repeat":"daily","slots_per_period":0,"states":{},"slots":[]}"#,
        r#"{"enabled":true,"repeat":"daily","slots_per_period":1,"states":{"0":{}},"slots":[1]}"#,
        r#"{"enabled":true,"repeat":"daily","slots_per_period":2,"states":{"0":{}},"slots":[0]}"#,
        r#"{"enabled":true,"repeat":"daily","slots_per_period":1,"states":{"16":{}},"slots":[16]}"#,
        r#"{"enabled":true,"repeat":"daily","slots_per_period":1,"states":{"0":{},"0x0":{}},"slots":[0]}"#,
        r#"{"enabled":true,"repeat":"daily","slots_per_period":1,"states":{"0":{"entry_rpc":["missing.command()"]}},"slots":[0]}"#,
        r#"{"enabled":true,"repeat":"daily","slots_per_period":1,"states":{"0":{"entry_rpc":["audio.set_enabled(1)"]}},"slots":[0]}"#,
        r#"{"enabled":true,"repeat":"daily","slots_per_period":1,"states":{"0":{"entry_rpc":["audio.set_sampling_rate(123)"]}},"slots":[0]}"#,
        r#"{"enabled":true,"repeat":"daily","slots_per_period":1,"states":{"0":{"entry_rpc":["system.reboot();system.reboot()"]}},"slots":[0]}"#,
        r#"{"enabled":false,"enabled":true}"#,
    ] {
        let mut journal = Journal::new(initial.storage_mut().clone());
        let document = std::format!("{{\"schema_version\":1,\"schedule\":{schedule}}}");
        let report = boot(
            SdInput::File(document.as_bytes()),
            &mut journal,
            &mut Target::default(),
        );
        assert_eq!(report.source, Source::Flash, "accepted {schedule}");
        assert!(report.sd_error.is_some());
        assert_eq!(report.snapshot, saved);
        assert_eq!(journal.latest().unwrap().unwrap().generation, 1);
    }
}

#[test]
fn interrupted_schedule_replacement_keeps_the_previous_committed_schedule() {
    let mut initial = Journal::new(Flash::default());
    let saved = boot(
        SdInput::File(SCHEDULED),
        &mut initial,
        &mut Target::default(),
    )
    .snapshot;
    for cut in 0..=65 {
        let mut media = initial.storage_mut().clone();
        media.budget = Some(cut);
        let mut journal = Journal::new(media);
        let report = boot(
            SdInput::File(br#"{"schema_version":1,"schedule":{"enabled":false}}"#),
            &mut journal,
            &mut Target::default(),
        );
        let restored = boot(SdInput::Missing, &mut journal, &mut Target::default());
        assert_eq!(restored.snapshot, report.snapshot);
        if report.source == Source::Flash {
            assert_eq!(report.snapshot, saved);
        } else {
            assert!(!report.snapshot.schedule().unwrap().enabled);
        }
    }
}

#[test]
fn oversized_schedule_chains_are_rejected_before_any_settings_are_applied() {
    let command = r#""audio.set_sampling_rate(16000)""#;
    for count in [8, 9] {
        let commands = std::iter::repeat(command)
            .take(count)
            .collect::<Vec<_>>()
            .join(",");
        let document = std::format!(
            r#"{{"schema_version":1,"schedule":{{"enabled":true,"repeat":"daily","slots_per_period":2,
            "states":{{"0":{{"entry_rpc":[{commands}]}},"1":{{"entry_rpc":["audio.set_enabled(true)"]}}}},"slots":[0,1]}}}}"#
        );
        let mut journal = Journal::new(Flash::default());
        let report = boot(
            SdInput::File(document.as_bytes()),
            &mut journal,
            &mut Target::default(),
        );
        assert_eq!(report.source, Source::Defaults);
        assert!(report.sd_error.is_some());
        assert_eq!(journal.storage_mut().writes, 0);
    }
}

#[test]
fn frozen_schedule_executes_from_the_selected_committed_bytes_and_survives_reboot() {
    let mut journal = Journal::new(Flash::default());
    let report = boot(
        SdInput::File(SCHEDULED),
        &mut journal,
        &mut Target::default(),
    );
    let expected = report.snapshot.schedule().unwrap().encode().unwrap();
    let backup = journal.storage_mut().clone();
    let frozen = journal.freeze(report.record);
    let view = frozen.schedule(&REGISTRY).unwrap().unwrap();
    assert_eq!(view.as_bytes(), expected.as_slice());
    let payload = frozen.payload().unwrap().unwrap();
    let offset = payload
        .windows(expected.len())
        .position(|bytes| bytes == expected.as_slice())
        .unwrap();
    assert_eq!(view.as_bytes().as_ptr(), payload[offset..].as_ptr());
    let mut scheduler =
        raylar_scheduler_service::Scheduler::new(Some(view), &REGISTRY, &mut |_| {}).unwrap();
    let mut target = Target::default();
    scheduler
        .poll(
            Some(raylar_time_service::UtcTimestamp::new(0, 0).unwrap()),
            true,
            &REGISTRY,
            &mut target,
            &mut |_| {},
        )
        .unwrap();
    assert_eq!(target.calls, ["disable"]);
    let mut reboot = Journal::new(backup);
    let report = boot(SdInput::Missing, &mut reboot, &mut Target::default());
    let frozen = reboot.freeze(report.record);
    assert_eq!(
        frozen.schedule(&REGISTRY).unwrap().unwrap().as_bytes(),
        expected.as_slice()
    );
}

#[test]
fn frozen_record_uses_explicit_selection_rather_than_a_newer_unapplied_generation() {
    let mut journal = Journal::new(Flash::default());
    let report = boot(
        SdInput::File(SCHEDULED),
        &mut journal,
        &mut Target::default(),
    );
    let expected = report.snapshot.schedule().unwrap().encode().unwrap();
    let replacement = manager()
        .resolve(
            br#"{"schema_version":1,"schedule":{"enabled":false}}"#,
            &REGISTRY,
            &validate,
        )
        .unwrap();
    journal.persist(&replacement.encode().unwrap()).unwrap();
    let frozen = journal.freeze(report.record);
    assert_eq!(
        frozen.schedule(&REGISTRY).unwrap().unwrap().as_bytes(),
        expected.as_slice()
    );
}

#[test]
fn frozen_disabled_missing_corrupt_and_uncommitted_schedules_are_safe() {
    let mut journal = Journal::new(Flash::default());
    let report = boot(
        SdInput::File(br#"{"schema_version":1}"#),
        &mut journal,
        &mut Target::default(),
    );
    assert!(journal
        .freeze(report.record)
        .schedule(&REGISTRY)
        .unwrap()
        .is_none());
    let mut journal = Journal::new(Flash::default());
    let report = boot(
        SdInput::File(br#"{"schema_version":1,"schedule":{"enabled":false}}"#),
        &mut journal,
        &mut Target::default(),
    );
    assert!(!journal
        .freeze(report.record)
        .schedule(&REGISTRY)
        .unwrap()
        .unwrap()
        .enabled());
    let mut journal = Journal::new(Flash::default());
    let report = boot(
        SdInput::File(SCHEDULED),
        &mut journal,
        &mut Target::default(),
    );
    journal.storage_mut().bytes[32] ^= 1;
    assert!(journal.freeze(report.record).schedule(&REGISTRY).is_err());
    let mut journal = Journal::new(Flash::default());
    let report = boot(
        SdInput::File(SCHEDULED),
        &mut journal,
        &mut Target::default(),
    );
    journal.storage_mut().bytes[RECORD_BYTES - 16] = 0;
    assert!(journal.freeze(report.record).schedule(&REGISTRY).is_err());
    let frozen = Journal::new(Flash::default()).freeze(None);
    assert!(frozen.schedule(&REGISTRY).unwrap().is_none());
}

#[test]
fn post_commit_verification_failure_keeps_the_schedule_actually_restored() {
    struct Media {
        flash: Flash,
        fail_after_commit: bool,
        reject_next_read: bool,
    }
    impl FlashStorage for Media {
        fn read(
            &mut self,
            slot: usize,
            offset: usize,
            bytes: &mut [u8],
        ) -> core::result::Result<(), persistence::Error> {
            if self.reject_next_read {
                self.reject_next_read = false;
                return Err(persistence::Error::Io);
            }
            self.flash.read(slot, offset, bytes)
        }
        fn erase(&mut self, slot: usize) -> core::result::Result<(), persistence::Error> {
            self.flash.erase(slot)
        }
        fn write(
            &mut self,
            slot: usize,
            offset: usize,
            bytes: &[u8],
        ) -> core::result::Result<(), persistence::Error> {
            self.flash.write(slot, offset, bytes)?;
            if self.fail_after_commit && offset == RECORD_BYTES - 16 {
                self.reject_next_read = true;
            }
            Ok(())
        }
    }
    impl persistence::MappedFlashStorage for Media {
        fn mapped_slot(&self, slot: usize) -> core::result::Result<&[u8], persistence::Error> {
            self.flash.mapped_slot(slot)
        }
    }
    let mut initial = Journal::new(Flash::default());
    let original = boot(
        SdInput::File(SCHEDULED),
        &mut initial,
        &mut Target::default(),
    );
    let expected = original.snapshot.schedule().unwrap().encode().unwrap();
    let mut journal = Journal::new(Media {
        flash: initial.into_inner(),
        fail_after_commit: true,
        reject_next_read: false,
    });
    let restored = manager()
        .boot(
            SdInput::File(br#"{"schema_version":1,"schedule":{"enabled":false}}"#),
            &REGISTRY,
            &mut Target::default(),
            &validate,
            &mut journal,
        )
        .unwrap();
    assert_eq!(restored.source, Source::Flash);
    assert!(restored.sd_error.is_some());
    assert_eq!(journal.latest().unwrap().unwrap().generation, 2);
    assert_eq!(restored.record.unwrap().generation, 1);
    let frozen = journal.freeze(restored.record);
    assert_eq!(
        frozen.schedule(&REGISTRY).unwrap().unwrap().as_bytes(),
        expected.as_slice()
    );
}
