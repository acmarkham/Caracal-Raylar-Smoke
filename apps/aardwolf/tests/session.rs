use crate::recording::Session;
use raylar_audio_recorder_service::*;
use raylar_audiosource::{AudioFormat, AudioSource};
use raylar_storage_service::StorageLayout;
use raylar_time_service::UtcTimestamp;
use std::{
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
    vec,
    vec::Vec,
};

struct Metadata;
impl MetadataSource for Metadata {
    fn snapshot(&self) -> Option<RecordingMetadata> {
        let mut m = RecordingMetadata::new(UtcTimestamp::new(1700000040, 0).unwrap());
        m.device_id.push_str("common-test").unwrap();
        m.boot_id = Some(42);
        m.utc_status = 1;
        m.uncertainty_us = 100;
        m.firmware_version.push_str("test").unwrap();
        Some(m)
    }
    fn utc_at_ticks(&self, t: u64) -> Option<UtcTimestamp> {
        Some(UtcTimestamp::from_micros(1700000040000000 + t as i64))
    }
}
#[derive(Default)]
struct Storage {
    files: Vec<Vec<u8>>,
    closed: usize,
    suffixes: Vec<std::string::String>,
}
impl RecordingStorage for Storage {
    type Error = ();
    type Handle = usize;
    async fn begin_audio_stream(
        &mut self,
        _: StorageLayout,
        _: UtcTimestamp,
        suffix: &str,
    ) -> Result<usize, ()> {
        self.files.push(Vec::new());
        self.suffixes.push(suffix.into());
        Ok(self.files.len() - 1)
    }
    async fn append_audio(&mut self, h: usize, b: &[u8]) -> Result<(), ()> {
        self.files[h].extend_from_slice(b);
        Ok(())
    }
    async fn rewrite_audio(&mut self, h: usize, o: u64, b: &[u8]) -> Result<(), ()> {
        self.files[h][o as usize..o as usize + b.len()].copy_from_slice(b);
        Ok(())
    }
    async fn finish_audio(&mut self, _: usize) -> Result<(), ()> {
        self.closed += 1;
        Ok(())
    }
}
struct Wakeup;
impl Wake for Wakeup {
    fn wake(self: Arc<Self>) {}
}
fn block_on<F: core::future::Future>(f: F) -> F::Output {
    let w = Waker::from(Arc::new(Wakeup));
    let mut cx = Context::from_waker(&w);
    let mut f = core::pin::pin!(f);
    loop {
        match f.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}
fn exercise<const N: usize>() {
    let source = AudioSource::<1536, 1>::new(AudioFormat::new(16000, N as u8, 1000000));
    let mut pcm = vec![0; 256 * N];
    let mut side = vec![0; 4096];
    let mut ref_pcm = vec![0; 256];
    let mut ref_out = vec![0; 1056];
    let raw = ChannelRecorder::<_, _, 1536, 1, N>::new(
        &source,
        Storage::default(),
        Metadata,
        HexaphonicConfig {
            recorder: AudioRecorderConfig {
                recording_seconds: 60,
                storage_layout: StorageLayout::HourlyFolders,
            },
            spatial: raylar_crcl_encoder_service::Config {
                block_frames: 256,
                ..crate::settings::CRCL_CONFIG
            },
            reference: ReferenceFormat::Wav,
            capture: CaptureParameters {
                pdm_clock_hz: 3200000,
                sinc_order: 4,
                decimation: 200,
                cic_scale: 8,
                hpf_enabled: false,
                pcm_shift: 0,
                gain_tenths_db: 0,
                origin_ticks: None,
            },
            calibration_id: None,
        },
        HexaphonicBuffers {
            pcm: &mut pcm,
            spatial_output: &mut side,
            reference_pcm: &mut ref_pcm,
            reference_output: &mut ref_out,
        },
    )
    .unwrap();
    let mut r = Session::new(raw).unwrap();
    block_on(r.start_at(UtcTimestamp::new(1700000040, 0).unwrap())).unwrap();
    source.write(&vec![123456; 256 * N], 0).unwrap();
    block_on(r.record_next_with_source_timeout(embassy_time::Duration::from_secs(1))).unwrap();
    source.write(&vec![654321; 1000 * N], 16000).unwrap();
    let lost = 1000 - 1536 / N;
    if !crate::settings::FILL_AUDIO_GAPS {
        assert!(matches!(
            block_on(r.record_next_with_source_timeout(embassy_time::Duration::from_secs(1))),
            Err(AudioRecorderError::Discontinuity { .. })
        ));
        return;
    }
    let mut accepted = 256;
    let mut padding = 0;
    let mut gaps = Vec::new();
    while accepted < 1256 {
        let p = block_on(r.record_next_with_source_timeout(embassy_time::Duration::from_secs(1)))
            .unwrap();
        accepted += p.pcm_samples / N;
        padding += p.dropped_samples / N as u64;
        if let Some(g) = r.take_gap() {
            gaps.push(g);
        }
    }
    block_on(r.stop()).unwrap();
    assert_eq!(padding, lost as u64);
    assert_eq!(
        gaps,
        vec![crate::recording::Gap {
            first_source_frame: 256,
            frames: lost as u64
        }]
    );
    assert_eq!(r.storage().closed, 2);
    let values: Vec<i32> = r.storage().files[0][1024..]
        .chunks_exact(4)
        .map(|b| i32::from_le_bytes(b.try_into().unwrap()))
        .collect();
    assert_eq!(&values[..256], &vec![123456; 256]);
    assert!(values[256..256 + lost].iter().all(|&v| v == 0));
    assert!(values[256 + lost..].iter().all(|&v| v == 654321));
}
#[test]
fn common_session_recovers_on_four_channels() {
    exercise::<4>();
}
#[test]
fn common_session_recovers_on_six_channels() {
    exercise::<6>();
}

#[test]
fn runtime_mono_uses_shared_gap_policy_and_reports_recovery() {
    use crate::recording::{Gap, RuntimeRecorder};
    const ENCODE: usize = flac_frame_capacity(256);
    let source = AudioSource::<1024, 1>::new(AudioFormat::new(32000, 1, 1_000_000));
    let mut pcm = [0; 1024];
    let mut side = [0; 4096];
    let mut ref_pcm = [0; 256];
    let mut ref_out = [0; ENCODE];
    let mut r = RuntimeRecorder::<_, _, 1024, 1, ENCODE, 256>::new(
        &source,
        Storage::default(),
        Metadata,
        HexaphonicConfig {
            recorder: AudioRecorderConfig {
                recording_seconds: 60,
                storage_layout: StorageLayout::Flat,
            },
            spatial: crate::settings::CRCL_CONFIG,
            reference: ReferenceFormat::Flac(FlacConfig {
                sample_rate_hz: 32000,
                block_samples: 256,
                ..FlacConfig::default()
            }),
            capture: CaptureParameters {
                pdm_clock_hz: 3200000,
                sinc_order: 4,
                decimation: 100,
                cic_scale: 8,
                hpf_enabled: false,
                pcm_shift: 0,
                gain_tenths_db: 0,
                origin_ticks: None,
            },
            calibration_id: None,
        },
        HexaphonicBuffers {
            pcm: &mut pcm,
            spatial_output: &mut side,
            reference_pcm: &mut ref_pcm,
            reference_output: &mut ref_out,
        },
    )
    .unwrap();
    let timeout = embassy_time::Duration::from_secs(1);
    block_on(r.start_at(UtcTimestamp::new(1700000040, 0).unwrap())).unwrap();
    source.write(&[123; 7], 0).unwrap();
    block_on(r.record_next_with_source_timeout(timeout)).unwrap();
    source.write(&[456; 1852], 7 * 1_000_000 / 32000).unwrap();
    if !crate::settings::FILL_AUDIO_GAPS {
        assert!(matches!(
            block_on(r.record_next_with_source_timeout(timeout)),
            Err(AudioRecorderError::Discontinuity { .. })
        ));
        return;
    }
    let mut accepted = 7;
    let mut padding = 0;
    let mut gaps = Vec::new();
    while accepted < 1859 {
        let p = block_on(r.record_next_with_source_timeout(timeout)).unwrap();
        accepted += p.pcm_samples;
        padding += p.dropped_samples;
        if let Some(g) = r.take_gap() {
            gaps.push(g);
        }
    }
    assert_eq!(padding, 828);
    assert_eq!(
        gaps,
        vec![Gap {
            first_source_frame: 7,
            frames: 828
        }]
    );
    block_on(r.stop()).unwrap();
    assert_eq!(r.storage().closed, 1);
    let properties = u64::from_be_bytes(r.storage().files[0][18..26].try_into().unwrap());
    assert_eq!(properties & ((1 << 36) - 1), 1859);
}

#[test]
fn runtime_changes_close_files_and_rebuild_headers_before_rotation() {
    use crate::recording::RuntimeRecorder;
    const ENCODE: usize = flac_frame_capacity(256);
    let source = AudioSource::<3072, 1>::new(AudioFormat::new(16_000, 1, 1_000_000));
    let mut pcm = vec![0; 256 * 6];
    let mut side = vec![0; 8192];
    let mut ref_pcm = vec![0; 256];
    let mut ref_out = vec![0; ENCODE];
    let config = |rate| HexaphonicConfig {
        recorder: AudioRecorderConfig {
            // Every transition below happens long before normal rotation.
            recording_seconds: 3600,
            storage_layout: StorageLayout::HourlyFolders,
        },
        spatial: raylar_crcl_encoder_service::Config {
            block_frames: 256,
            ..crate::settings::CRCL_CONFIG
        },
        reference: ReferenceFormat::Flac(FlacConfig {
            sample_rate_hz: rate,
            block_samples: 256,
            ..FlacConfig::default()
        }),
        capture: CaptureParameters {
            pdm_clock_hz: 3_200_000,
            sinc_order: 4,
            decimation: 200,
            cic_scale: 8,
            hpf_enabled: true,
            pcm_shift: 8,
            gain_tenths_db: 0,
            origin_ticks: None,
        },
        calibration_id: None,
    };
    let mut recorder = RuntimeRecorder::<_, _, 3072, 1, ENCODE, 256>::new(
        &source,
        Storage::default(),
        Metadata,
        config(16_000),
        HexaphonicBuffers {
            pcm: &mut pcm,
            spatial_output: &mut side,
            reference_pcm: &mut ref_pcm,
            reference_output: &mut ref_out,
        },
    )
    .unwrap();
    // Exercise both directions through every variant, rate-only changes,
    // channel-only changes and a fresh session using the same format.
    let profiles = [
        (16_000, 1),
        (32_000, 1),
        (32_000, 4),
        (16_000, 4),
        (16_000, 6),
        (8_000, 6),
        (96_000, 1),
        (16_000, 6),
        (16_000, 4),
        (16_000, 1),
        (16_000, 1),
    ];
    let mut expected_files = 0;
    for (epoch, (rate, channels)) in profiles.into_iter().enumerate() {
        recorder
            .reconfigure_stopped(AudioFormat::new(rate, channels, 1_000_000), config(rate))
            .unwrap();
        let utc = UtcTimestamp::new(1_700_000_040 + epoch as i64, 0).unwrap();
        // A second transition can arrive before the first DMA packet. Stopping
        // that session must release pending headers without materializing files.
        block_on(recorder.start_at(utc)).unwrap();
        block_on(recorder.stop()).unwrap();
        assert_eq!(recorder.storage().files.len(), expected_files);
        recorder
            .reconfigure_stopped(AudioFormat::new(rate, channels, 1_000_000), config(rate))
            .unwrap();
        block_on(recorder.start_at(utc)).unwrap();
        source
            .write(
                &vec![123456 + epoch as i32; 256 * channels as usize],
                epoch as u64 * 1_000_000,
            )
            .unwrap();
        let progress = block_on(
            recorder.record_next_with_source_timeout(embassy_time::Duration::from_secs(1)),
        )
        .unwrap();
        assert!(!progress.rotated);
        block_on(recorder.stop()).unwrap();
        let flac = &recorder.storage().files[expected_files];
        assert_eq!(recorder.storage().suffixes[expected_files], "flac");
        assert_eq!(&flac[..4], b"fLaC");
        let properties = u64::from_be_bytes(flac[18..26].try_into().unwrap());
        assert_eq!(properties >> 44, u64::from(rate));
        assert_eq!((properties >> 41) & 7, 0); // MIC1 reference is always mono.
        assert_eq!(properties & ((1 << 36) - 1), 256);
        expected_files += 1;
        if channels != 1 {
            assert_eq!(recorder.storage().suffixes[expected_files], "CRCL");
            let crcl = &recorder.storage().files[expected_files];
            assert_eq!(&crcl[..4], b"CRCL");
            assert_eq!(u32::from_le_bytes(crcl[32..36].try_into().unwrap()), rate);
            assert_eq!(crcl[38], channels);
            assert_eq!(crcl[39], channels - 1);
            assert_eq!(u64::from_le_bytes(crcl[44..52].try_into().unwrap()), 0);
            expected_files += 1;
        }
        assert_eq!(recorder.storage().files.len(), expected_files);
        assert_eq!(recorder.storage().closed, expected_files);
    }
}

#[test]
fn stopped_recorder_with_no_pcm_can_release_reader_and_workspaces() {
    // Transitions can overtake file creation. A pending FLAC header must not
    // keep a reader registered or force an empty output file on reconfigure.
    let source = AudioSource::<1024, 1>::new(AudioFormat::new(16_000, 1, 1_000_000));
    let mut encoded = [0; flac_frame_capacity(256)];
    let mut pcm = [0; 256];
    let mut recorder =
        AudioRecorder::<_, _, 1024, 1, { flac_frame_capacity(256) }, 256>::new_flac_with_buffers(
            &source,
            Storage::default(),
            Metadata,
            AudioRecorderConfig {
                recording_seconds: 3600,
                storage_layout: StorageLayout::HourlyFolders,
            },
            FlacConfig {
                sample_rate_hz: 16_000,
                block_samples: 256,
                ..FlacConfig::default()
            },
            &mut encoded,
            &mut pcm,
        )
        .unwrap();
    block_on(recorder.start_at(UtcTimestamp::new(1_700_000_040, 0).unwrap())).unwrap();
    block_on(recorder.stop()).unwrap();
    let (storage, _, buffers) = recorder.into_stopped_parts();
    assert!(storage.files.is_empty());
    let _ = buffers.into_parts();
    source
        .reconfigure_stopped(AudioFormat::new(32_000, 1, 1_000_000))
        .unwrap();
}
