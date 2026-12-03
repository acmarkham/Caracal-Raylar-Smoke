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
}
impl RecordingStorage for Storage {
    type Error = ();
    type Handle = usize;
    async fn begin_audio_stream(
        &mut self,
        _: StorageLayout,
        _: UtcTimestamp,
        _: &str,
    ) -> Result<usize, ()> {
        self.files.push(Vec::new());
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
