use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::vec::Vec;

use raylar_audiosource::{AudioFormat, AudioSource};
use raylar_time_service::UtcTimestamp;

use super::*;
use crate::RecordingMetadata;

struct FixedMetadata;

struct RecorderContext<'a>(&'a mut dyn crate::rpc::RecordingControl);

impl crate::rpc::Context for RecorderContext<'_> {
    fn recording(&mut self) -> Option<&mut (dyn crate::rpc::RecordingControl + '_)> {
        Some(self.0)
    }
}

fn rpc_set_format(
    recorder: &mut dyn crate::rpc::RecordingControl,
    format: crate::rpc::RecordingFormat,
) -> raylar_rpc_service::Result {
    use raylar_rpc_service::RpcType;
    crate::rpc::Commands::<RecorderContext<'_>>::COMMANDS[0]
        .invoke(&[format.into_value()], &mut RecorderContext(recorder))
}

#[test]
fn rpc_switches_container_between_sessions_and_preserves_flac_configuration() {
    use crate::rpc::RecordingFormat;
    use raylar_rpc_service::Value;
    let source = AudioSource::<4096, 1>::new(AudioFormat::new(16_000, 1, 1_000_000));
    let config = FlacConfig {
        bits_per_sample: 24,
        block_samples: 1024,
        prediction: crate::FlacPrediction::Fixed(1),
        ..FlacConfig::default()
    };
    let mut recorder = AudioRecorder::<_, _, 4096, 1, 4128, 1024>::new_flac(
        &source,
        MockStorage::default(),
        FixedMetadata,
        AudioRecorderConfig::default(),
        config,
    )
    .unwrap();
    for (index, format) in [RecordingFormat::Wav, RecordingFormat::Flac]
        .into_iter()
        .enumerate()
    {
        assert_eq!(rpc_set_format(&mut recorder, format), Ok(Value::Unit));
        block_on(recorder.start()).unwrap();
        source.write(&[7; 1032], index as u64 * 64_500).unwrap();
        block_on(recorder.record_next()).unwrap();
        if format == RecordingFormat::Flac {
            block_on(recorder.record_next()).unwrap();
        }
        block_on(recorder.stop()).unwrap();
    }
    assert_eq!(recorder.storage().suffixes, ["wav", "flac"]);
    assert_eq!(&recorder.storage().files[0][..4], b"RIFF");
    assert_eq!(&recorder.storage().files[1][..4], b"fLaC");
    assert_eq!(flac_count(&recorder.storage().files[1]), 1032);
    assert_eq!(recorder.flac_config, Some(config));
}

#[test]
fn rpc_format_change_is_rejected_during_pending_and_open_recordings() {
    use crate::rpc::RecordingFormat;
    use raylar_rpc_service::Error;
    let source = AudioSource::<4096, 1>::new(AudioFormat::new(16_000, 1, 1_000_000));
    let mut recorder = AudioRecorder::<_, _, 4096, 1, 4128, 1024>::new_flac(
        &source,
        MockStorage::default(),
        FixedMetadata,
        AudioRecorderConfig::default(),
        FlacConfig {
            block_samples: 1024,
            ..FlacConfig::default()
        },
    )
    .unwrap();
    block_on(recorder.start()).unwrap();
    assert_eq!(
        rpc_set_format(&mut recorder, RecordingFormat::Wav),
        Err(Error::ServiceUnavailable {
            service: "recording"
        })
    );
    source.write(&[1; 16], 0).unwrap();
    block_on(recorder.record_next()).unwrap();
    assert_eq!(
        rpc_set_format(&mut recorder, RecordingFormat::Wav),
        Err(Error::ServiceUnavailable {
            service: "recording"
        })
    );
    block_on(recorder.stop()).unwrap();
    assert_eq!(recorder.storage().suffixes, ["flac"]);
    assert_eq!(flac_count(&recorder.storage().files[0]), 16);
    assert!(rpc_set_format(&mut recorder, RecordingFormat::Wav).is_ok());
}

#[test]
fn rpc_format_change_checks_codec_buffers_and_channel_support_atomically() {
    use crate::rpc::RecordingFormat;
    use raylar_rpc_service::{Error, Value};
    let source = AudioSource::<24, 1>::new(AudioFormat::new(16_000, 6, 1_000_000));
    let mut recorder = AudioRecorder::<_, _, 24, 1, 24>::new(
        &source,
        MockStorage::default(),
        FixedMetadata,
        AudioRecorderConfig::default(),
    )
    .unwrap();
    assert_eq!(
        rpc_set_format(&mut recorder, RecordingFormat::Flac),
        Err(Error::UnsupportedValue { index: 0 })
    );
    assert!(matches!(recorder.container, Container::Wav(_)));
    let source = AudioSource::<4096, 1>::new(AudioFormat::new(16_000, 1, 1_000_000));
    let mut small = AudioRecorder::<_, _, 4096, 1, 16>::new(
        &source,
        MockStorage::default(),
        FixedMetadata,
        AudioRecorderConfig::default(),
    )
    .unwrap();
    assert_eq!(
        rpc_set_format(&mut small, RecordingFormat::Flac),
        Err(Error::UnsupportedValue { index: 0 })
    );
    assert!(matches!(small.container, Container::Wav(_)));
    drop(small);
    let mut capable = AudioRecorder::<_, _, 4096, 1, 4128, 1024>::new(
        &source,
        MockStorage::default(),
        FixedMetadata,
        AudioRecorderConfig::default(),
    )
    .unwrap();
    assert_eq!(
        rpc_set_format(&mut capable, RecordingFormat::Flac),
        Ok(Value::Unit)
    );
    assert_eq!(capable.flac_config.unwrap().block_samples, 1024);
    block_on(capable.start()).unwrap();
    source.write(&[1; 16], 0).unwrap();
    block_on(capable.record_next()).unwrap();
    block_on(capable.stop()).unwrap();
    assert_eq!(capable.storage().suffixes, ["flac"]);
    assert_eq!(flac_count(&capable.storage().files[0]), 16);
}

impl MetadataSource for FixedMetadata {
    fn snapshot(&self) -> Option<RecordingMetadata> {
        Some(RecordingMetadata::new(
            UtcTimestamp::new(1_700_000_000, 0).unwrap(),
        ))
    }
}

#[derive(Default)]
struct MockStorage {
    reservations: Vec<u64>,
    writes: Vec<Vec<u8>>,
    files: Vec<Vec<u8>>,
    suffixes: Vec<std::string::String>,
    rewrites: Vec<(u64, Vec<u8>)>,
    fail_append: bool,
    fail_rewrite: bool,
    fail_finish: bool,
    layouts: Vec<StorageLayout>,
    starts: Vec<UtcTimestamp>,
    finishes: usize,
    next_handle: u8,
}

impl RecordingStorage for MockStorage {
    type Error = ();
    type Handle = u8;

    async fn preallocate_audio(&mut self, stream: u8, bytes: u64) -> Result<(), ()> {
        assert!(self.files[stream as usize - 1].is_empty());
        self.reservations.push(bytes);
        Ok(())
    }

    async fn begin_audio_stream(
        &mut self,
        layout: StorageLayout,
        started_utc: UtcTimestamp,
        suffix: &str,
    ) -> Result<Self::Handle, Self::Error> {
        self.layouts.push(layout);
        self.starts.push(started_utc);
        self.files.push(Vec::new());
        self.suffixes.push(suffix.into());
        self.next_handle += 1;
        Ok(self.next_handle)
    }

    async fn append_audio(
        &mut self,
        stream: Self::Handle,
        bytes: &[u8],
    ) -> Result<(), Self::Error> {
        if self.fail_append {
            return Err(());
        }
        self.writes.push(bytes.to_vec());
        self.files[stream as usize - 1].extend_from_slice(bytes);
        Ok(())
    }

    async fn finish_audio(&mut self, _stream: Self::Handle) -> Result<(), Self::Error> {
        self.finishes += 1;
        if self.fail_finish {
            Err(())
        } else {
            Ok(())
        }
    }

    async fn rewrite_audio(
        &mut self,
        stream: Self::Handle,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), Self::Error> {
        if self.fail_rewrite {
            return Err(());
        }
        self.rewrites.push((offset, bytes.to_vec()));
        self.files[stream as usize - 1][offset as usize..offset as usize + bytes.len()]
            .copy_from_slice(bytes);
        Ok(())
    }
}

struct NoopWake;

impl Wake for NoopWake {
    fn wake(self: Arc<Self>) {}
}

fn block_on<F: core::future::Future>(future: F) -> F::Output {
    let waker = Waker::from(Arc::new(NoopWake));
    let mut context = Context::from_waker(&waker);
    let mut future = core::pin::pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

#[test]
fn recorder_owns_rotation_at_an_exact_sample_boundary() {
    let source = AudioSource::<16, 1>::new(AudioFormat::new(4, 1, 1_000_000));
    let config = AudioRecorderConfig {
        recording_seconds: 1,
        storage_layout: StorageLayout::DailyFolders,
    };
    let mut recorder = AudioRecorder::<_, _, 16, 1, 16>::new(
        &source,
        MockStorage::default(),
        FixedMetadata,
        config,
    )
    .unwrap();

    source.write(&[99, 99], 0).unwrap();
    block_on(recorder.start()).unwrap();
    source.write(&[1, -2, 3, -4], 250).unwrap();
    let progress = block_on(recorder.record_next()).unwrap();

    assert_eq!(progress.pcm_samples, 4);
    assert_eq!(progress.encoded_frames, 4); // WAV must keep the application health watchdog alive.
    assert!(progress.rotated);
    assert_eq!(recorder.storage().finishes, 1);
    assert_eq!(recorder.storage().layouts, [StorageLayout::DailyFolders; 2]);
    assert_eq!(&recorder.storage().writes[0][..4], b"RIFF");
    assert_eq!(
        recorder.storage().writes[1],
        [1i32, -2, 3, -4]
            .into_iter()
            .flat_map(i32::to_le_bytes)
            .collect::<Vec<_>>()
    );
    assert_eq!(&recorder.storage().writes[2][..4], b"RIFF");

    block_on(recorder.stop()).unwrap();
    assert_eq!(recorder.storage().finishes, 2);
}

#[test]
fn read_is_split_instead_of_crossing_the_recording_boundary() {
    let source = AudioSource::<16, 1>::new(AudioFormat::new(2, 1, 1_000_000));
    let config = AudioRecorderConfig {
        recording_seconds: 1,
        storage_layout: StorageLayout::Flat,
    };
    let mut recorder = AudioRecorder::<_, _, 16, 1, 16>::new(
        &source,
        MockStorage::default(),
        FixedMetadata,
        config,
    )
    .unwrap();

    block_on(recorder.start()).unwrap();
    source.write(&[1, 2, 3, 4], 0).unwrap();
    let first = block_on(recorder.record_next()).unwrap();
    let second = block_on(recorder.record_next()).unwrap();

    assert_eq!(first.pcm_samples, 2);
    assert_eq!(second.pcm_samples, 2);
    assert!(first.rotated);
    assert!(second.rotated);
}

fn flac_count(bytes: &[u8]) -> u64 {
    assert_eq!(&bytes[..4], b"fLaC");
    u64::from_be_bytes(bytes[18..26].try_into().unwrap()) & ((1u64 << 36) - 1)
}

fn desktop_fixture(name: &str, file: &[u8], samples: &[i32]) {
    if let Some(folder) = std::env::var_os("RAYLAR_FLAC_TEST_OUTPUT") {
        let folder = std::path::PathBuf::from(folder);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(std::format!("{name}_32_2048.flac")), file).unwrap();
        let raw: Vec<_> = samples
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        std::fs::write(folder.join(std::format!("{name}_32_2048.s32le")), raw).unwrap();
    }
}

#[test]
fn flac_buffers_packets_and_flushes_the_tail_on_stop() {
    let source = AudioSource::<4096, 1>::new(AudioFormat::new(16000, 1, 1000000));
    let mut output = [0u8; 4128];
    let mut pcm = [0i32; 1024];
    let mut recorder = AudioRecorder::<_, _, 4096, 1, 4128, 1024>::new_flac_with_buffers(
        &source,
        MockStorage::default(),
        FixedMetadata,
        AudioRecorderConfig {
            recording_seconds: 60,
            storage_layout: StorageLayout::HourlyFolders,
        },
        FlacConfig {
            block_samples: 1024,
            prediction: crate::FlacPrediction::Fixed(1),
            ..FlacConfig::default()
        },
        &mut output,
        &mut pcm,
    )
    .unwrap();
    block_on(recorder.start()).unwrap();
    source.write(&[7; 11], 0).unwrap();
    assert_eq!(block_on(recorder.record_next()).unwrap().pcm_samples, 11);
    assert_eq!(recorder.storage().writes.len(), 1);
    source.write(&[-9; 13], 687).unwrap();
    block_on(recorder.record_next()).unwrap();
    block_on(recorder.stop()).unwrap();
    assert_eq!(recorder.storage().suffixes, ["flac"]);
    assert_eq!(recorder.storage().reservations.len(), 1);
    assert!(recorder.storage().reservations[0] >= 16000 * 10 * 4);
    assert_eq!(flac_count(&recorder.storage().files[0]), 24);
    assert_eq!(recorder.storage().writes.len(), 2);
    assert_eq!(recorder.storage().finishes, 1);
    assert_eq!(recorder.storage().rewrites[0].0, 8);
    desktop_fixture(
        "recorder-tail",
        &recorder.storage().files[0],
        &[&[7; 11][..], &[-9; 13][..]].concat(),
    );
}

#[test]
fn flac_minute_rotation_is_exact_and_preserves_the_next_packet() {
    let source = AudioSource::<4096, 1>::new(AudioFormat::new(16000, 1, 1000000));
    let mut recorder = AudioRecorder::<_, _, 4096, 1, 8224, 2048>::new_flac(
        &source,
        MockStorage::default(),
        FixedMetadata,
        AudioRecorderConfig {
            recording_seconds: 60,
            storage_layout: StorageLayout::HourlyFolders,
        },
        FlacConfig::default(),
    )
    .unwrap();
    block_on(recorder.start_at(UtcTimestamp::new(1700000040, 0).unwrap())).unwrap();
    let mut position = 0;
    while position < 960000 {
        let n = (960000 - position).min(1600);
        source
            .write(&[123; 1600][..n], position as u64 * 1000000 / 16000)
            .unwrap();
        let mut consumed = 0;
        while consumed < n {
            consumed += block_on(recorder.record_next()).unwrap().pcm_samples;
        }
        position += n;
    }
    assert_eq!(recorder.storage().finishes, 1);
    assert_eq!(flac_count(&recorder.storage().files[0]), 960000);
    assert_eq!(recorder.storage().starts.len(), 1);
    assert_eq!(recorder.storage().writes.len(), 470); // 1 header + 469 frames
    source.write(&[456; 3], 60000000).unwrap();
    block_on(recorder.record_next()).unwrap();
    assert_eq!(recorder.storage().starts[1].seconds, 1700000100);
    block_on(recorder.stop()).unwrap();
    assert_eq!(flac_count(&recorder.storage().files[1]), 3);
    desktop_fixture(
        "recorder-minute",
        &recorder.storage().files[0],
        &std::vec![123;960000],
    );
    desktop_fixture("recorder-next", &recorder.storage().files[1], &[456; 3]);
}

#[test]
fn flac_loss_closes_only_the_continuous_prefix() {
    let source = AudioSource::<4096, 1>::new(AudioFormat::new(16000, 1, 1000000));
    let mut recorder = AudioRecorder::<_, _, 4096, 1, 8224, 2048>::new_flac(
        &source,
        MockStorage::default(),
        FixedMetadata,
        AudioRecorderConfig::default(),
        FlacConfig::default(),
    )
    .unwrap();
    block_on(recorder.start()).unwrap();
    source.write(&[1; 7], 0).unwrap();
    block_on(recorder.record_next()).unwrap();
    source.report_discontinuity(9);
    source.write(&[2; 11], 5000).unwrap();
    assert_eq!(
        block_on(recorder.record_next()),
        Err(AudioRecorderError::Discontinuity { dropped_samples: 9 })
    );
    assert_eq!(flac_count(&recorder.storage().files[0]), 7);
    assert_eq!(recorder.storage().finishes, 1);
    desktop_fixture("recorder-gap-prefix", &recorder.storage().files[0], &[1; 7]);
    block_on(recorder.stop()).unwrap();
    assert_eq!(recorder.storage().finishes, 1);
}

#[test]
fn flac_overruns_fill_silence_across_rotation_and_resume_retained_pcm() {
    let source = AudioSource::<1024, 1>::new(AudioFormat::new(32000, 1, 1_000_000));
    let mut recorder = AudioRecorder::<_, _, 1024, 1, 1056, 256>::new_flac(
        &source,
        MockStorage::default(),
        FixedMetadata,
        AudioRecorderConfig {
            recording_seconds: 1,
            storage_layout: StorageLayout::Flat,
        },
        FlacConfig {
            sample_rate_hz: 32000,
            block_samples: 256,
            ..FlacConfig::default()
        },
    )
    .unwrap();
    recorder.set_silence_on_overrun(true).unwrap();
    block_on(recorder.start_at(UtcTimestamp::new(1700000040, 0).unwrap())).unwrap();
    source.write(&[123; 7], 0).unwrap();
    block_on(recorder.record_next()).unwrap();
    // Overflow the ring: retain the final 1024 real samples after a long gap.
    source
        .write(&std::vec![456; 32505], 7 * 1_000_000 / 32000)
        .unwrap();
    let mut silence = 0;
    while recorder.reader.stats().available_samples != 0 {
        let progress = block_on(recorder.record_next()).unwrap();
        silence += progress.dropped_samples;
    }
    assert_eq!(silence, 31481);
    block_on(recorder.stop()).unwrap();
    assert_eq!(recorder.storage().finishes, 2);
    assert_eq!(flac_count(&recorder.storage().files[0]), 32000);
    assert_eq!(flac_count(&recorder.storage().files[1]), 512);
    assert_eq!(recorder.storage().starts[1].seconds, 1700000041);
    let expected = [&[123; 7][..], &std::vec![0; 31481], &[456; 1024]].concat();
    desktop_fixture(
        "mono-gap-rotation",
        &recorder.storage().files[0],
        &expected[..32000],
    );
    desktop_fixture(
        "mono-gap-resumed",
        &recorder.storage().files[1],
        &expected[32000..],
    );
}

#[test]
fn flac_further_loss_during_padding_extends_gap_without_consuming_real_audio() {
    let source = AudioSource::<1024, 1>::new(AudioFormat::new(32000, 1, 1_000_000));
    let mut recorder = AudioRecorder::<_, _, 1024, 1, 1056, 256>::new_flac(
        &source,
        MockStorage::default(),
        FixedMetadata,
        AudioRecorderConfig::default(),
        FlacConfig {
            sample_rate_hz: 32000,
            block_samples: 256,
            ..FlacConfig::default()
        },
    )
    .unwrap();
    recorder.set_silence_on_overrun(true).unwrap();
    block_on(recorder.start()).unwrap();
    source.write(&[123; 7], 0).unwrap();
    block_on(recorder.record_next()).unwrap();
    source.write(&[456; 2048], 7 * 1_000_000 / 32000).unwrap();
    let first = block_on(recorder.record_next()).unwrap();
    assert_eq!(first.dropped_samples, 249);
    assert_eq!(recorder.reader.stats().available_samples, 1024);
    source
        .write(&[789; 1024], 2055 * 1_000_000 / 32000)
        .unwrap();
    let mut silence = first.dropped_samples;
    while recorder.reader.stats().available_samples != 0 {
        silence += block_on(recorder.record_next()).unwrap().dropped_samples;
    }
    block_on(recorder.stop()).unwrap();
    assert_eq!(silence, 2048);
    assert_eq!(flac_count(&recorder.storage().files[0]), 3079);
    desktop_fixture(
        "mono-gap-extended",
        &recorder.storage().files[0],
        &[&[123; 7][..], &[0; 2048], &[789; 1024]].concat(),
    );
}

#[test]
fn flac_silence_policy_still_rejects_inconsistent_timestamps() {
    let source = AudioSource::<1024, 1>::new(AudioFormat::new(32000, 1, 1_000_000));
    let mut recorder = AudioRecorder::<_, _, 1024, 1, 1056, 256>::new_flac(
        &source,
        MockStorage::default(),
        FixedMetadata,
        AudioRecorderConfig::default(),
        FlacConfig {
            sample_rate_hz: 32000,
            block_samples: 256,
            ..FlacConfig::default()
        },
    )
    .unwrap();
    recorder.set_silence_on_overrun(true).unwrap();
    block_on(recorder.start()).unwrap();
    assert_eq!(
        recorder.set_silence_on_overrun(false),
        Err(AudioRecorderError::InvalidConfig)
    );
    source.write(&[123; 7], 0).unwrap();
    block_on(recorder.record_next()).unwrap();
    source.report_discontinuity(828);
    source.write(&[456; 11], 100_000).unwrap();
    assert!(matches!(
        block_on(recorder.record_next()),
        Err(AudioRecorderError::Discontinuity { .. })
    ));
    assert_eq!(flac_count(&recorder.storage().files[0]), 7);
}

#[test]
fn flac_reported_828_sample_gap_is_zero_filled_at_both_rates() {
    for rate in [16000, 32000] {
        let source = AudioSource::<1024, 1>::new(AudioFormat::new(rate, 1, 1_000_000));
        let mut recorder = AudioRecorder::<_, _, 1024, 1, 1056, 256>::new_flac(
            &source,
            MockStorage::default(),
            FixedMetadata,
            AudioRecorderConfig::default(),
            FlacConfig {
                sample_rate_hz: rate,
                block_samples: 256,
                ..FlacConfig::default()
            },
        )
        .unwrap();
        recorder.set_silence_on_overrun(true).unwrap();
        block_on(recorder.start()).unwrap();
        source.write(&[123; 7], 0).unwrap();
        block_on(recorder.record_next()).unwrap();
        source
            .write(&[456; 1852], 7 * 1_000_000 / u64::from(rate))
            .unwrap();
        let mut silence = 0;
        while recorder.reader.stats().available_samples != 0 {
            silence += block_on(recorder.record_next()).unwrap().dropped_samples;
        }
        assert_eq!(silence, 828);
        block_on(recorder.stop()).unwrap();
        assert_eq!(flac_count(&recorder.storage().files[0]), 1859);
        desktop_fixture(
            &std::format!("mono-gap-828-{rate}"),
            &recorder.storage().files[0],
            &[&[123; 7][..], &[0; 828], &[456; 1024]].concat(),
        );
    }
}

#[test]
fn flac_append_and_finalization_errors_close_without_replaying_samples() {
    for failure in 0..3 {
        let source = AudioSource::<4096, 1>::new(AudioFormat::new(16000, 1, 1000000));
        let mut recorder = AudioRecorder::<_, _, 4096, 1, 8224, 2048>::new_flac(
            &source,
            MockStorage::default(),
            FixedMetadata,
            AudioRecorderConfig::default(),
            FlacConfig::default(),
        )
        .unwrap();
        block_on(recorder.start()).unwrap();
        source.write(&[1; 7], 0).unwrap();
        block_on(recorder.record_next()).unwrap();
        recorder.storage_mut().fail_append = failure == 0;
        recorder.storage_mut().fail_rewrite = failure == 1;
        recorder.storage_mut().fail_finish = failure == 2;
        assert_eq!(
            block_on(recorder.stop()),
            Err(AudioRecorderError::Storage(()))
        );
        let writes = recorder.storage().writes.len();
        block_on(recorder.stop()).unwrap();
        assert_eq!(recorder.storage().writes.len(), writes);
        assert_eq!(recorder.storage().finishes, 1);
    }
}

#[test]
fn wav_is_default_and_early_stop_updates_sizes_in_the_recorder() {
    let source = AudioSource::<16, 1>::new(AudioFormat::new(4, 1, 1000000));
    let mut recorder = AudioRecorder::<_, _, 16, 1, 16>::new(
        &source,
        MockStorage::default(),
        FixedMetadata,
        AudioRecorderConfig::default(),
    )
    .unwrap();
    block_on(recorder.start()).unwrap();
    source.write(&[1, 2, 3, 4], 0).unwrap();
    block_on(recorder.record_next()).unwrap();
    block_on(recorder.stop()).unwrap();
    let file = &recorder.storage().files[0];
    assert_eq!(recorder.storage().suffixes, ["wav"]);
    assert_eq!(recorder.storage().reservations, [4 * 10 * 4 + 512]);
    assert_eq!(u32::from_le_bytes(file[4..8].try_into().unwrap()), 520);
    assert_eq!(u32::from_le_bytes(file[508..512].try_into().unwrap()), 16);
}

#[test]
fn flac_does_not_materialize_an_empty_file_and_rejects_invalid_pcm() {
    let source = AudioSource::<4096, 1>::new(AudioFormat::new(16000, 1, 1000000));
    let mut recorder = AudioRecorder::<_, _, 4096, 1, 8224, 2048>::new_flac(
        &source,
        MockStorage::default(),
        FixedMetadata,
        AudioRecorderConfig::default(),
        FlacConfig {
            bits_per_sample: 8,
            ..FlacConfig::default()
        },
    )
    .unwrap();
    block_on(recorder.start()).unwrap();
    block_on(recorder.stop()).unwrap();
    assert!(recorder.storage().files.is_empty());
    block_on(recorder.start()).unwrap();
    source.write(&[128], 0).unwrap();
    block_on(recorder.record_next()).unwrap();
    assert_eq!(
        block_on(recorder.stop()),
        Err(AudioRecorderError::Codec(FlacError::SampleOutOfRange))
    );
    assert_eq!(recorder.storage().finishes, 1);
    block_on(recorder.stop()).unwrap();
}

struct PartialMinuteMetadata;

impl MetadataSource for PartialMinuteMetadata {
    fn snapshot(&self) -> Option<RecordingMetadata> {
        Some(RecordingMetadata::new(
            UtcTimestamp::new(1_700_000_038, 500_000).unwrap(),
        ))
    }
}

#[test]
fn first_recording_is_shortened_then_successors_start_on_the_boundary() {
    let source = AudioSource::<128, 1>::new(AudioFormat::new(4, 1, 1_000_000));
    let config = AudioRecorderConfig {
        recording_seconds: 60,
        storage_layout: StorageLayout::HourlyFolders,
    };
    let mut recorder = AudioRecorder::<_, _, 128, 1, 64>::new(
        &source,
        MockStorage::default(),
        PartialMinuteMetadata,
        config,
    )
    .unwrap();

    block_on(recorder.start()).unwrap();
    // 1_700_000_040 is the next multiple of 60: 1.5 seconds, or six frames.
    source.write(&[1, 2, 3, 4, 5, 6], 0).unwrap();
    let progress = block_on(recorder.record_next()).unwrap();

    assert!(progress.rotated);
    assert_eq!(recorder.storage().starts.len(), 2);
    assert_eq!(recorder.storage().starts[0].seconds, 1_700_000_038);
    assert_eq!(recorder.storage().starts[0].microseconds, 500_000);
    assert_eq!(recorder.storage().starts[1].seconds, 1_700_000_040);
    assert_eq!(recorder.storage().starts[1].microseconds, 0);
    assert_eq!(recorder.storage().starts[1].seconds % 60, 0);
    assert_eq!(
        u32::from_le_bytes(recorder.storage().writes[0][508..512].try_into().unwrap()),
        24
    );
    assert_eq!(
        u32::from_le_bytes(recorder.storage().writes[2][508..512].try_into().unwrap()),
        960
    );
}
