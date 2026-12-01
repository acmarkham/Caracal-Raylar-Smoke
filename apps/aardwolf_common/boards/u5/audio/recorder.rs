//! Select the startup recorder once; the recording task keeps one lifecycle.
use super::*;
use raylar_audio_recorder_service::{
    rpc::{RecordingControl, RecordingFormat},
    AudioRecorder, AudioRecorderConfig, CaptureParameters, ChannelRecorder, HexaphonicBuffers,
    HexaphonicConfig, LifecycleMetrics, RecorderProgress, RecordingStorage, ReferenceFormat,
};
use raylar_storage_service::StorageLayout;

type Metadata = TimeMetadataSource<'static, 4, 8>;
type Mono = AudioRecorder<
    'static,
    RecorderStorage,
    Metadata,
    CAPACITY,
    2,
    FLAC_BYTES,
    FLAC_SAMPLES,
    raylar_audio_recorder_service::BorrowedBuffers<'static, FLAC_BYTES, FLAC_SAMPLES>,
>;
type Spatial<const N: usize> =
    aardwolf_common::recording::Session<'static, RecorderStorage, Metadata, CAPACITY, 2, N>;
type Error = AudioRecorderError<<RecorderStorage as RecordingStorage>::Error>;

pub enum RuntimeRecorder {
    Mono(Mono),
    Quad(Spatial<4>),
    Hex(Spatial<6>),
}

fn paired<const N: usize>(storage: &'static SharedStorage, metadata: Metadata) -> Spatial<N> {
    let settings = super::super::configuration::settings();
    let profile = profile();
    let resolved = unwrap!(raylar_drivers::mic_array::stm32::resolve_config(
        profile.capture
    ));
    let flac = raylar_flac_encoder_service::Config {
        sample_rate_hz: settings.audio.sampling_rate_hz,
        ..crate::config::FLAC_CONFIG
    };
    let recorder = unwrap!(ChannelRecorder::new(
        &AUDIO,
        RecorderStorage::new(storage),
        metadata,
        HexaphonicConfig {
            recorder: AudioRecorderConfig {
                recording_seconds: crate::config::SEGMENT_SECONDS,
                storage_layout: StorageLayout::HourlyFolders
            },
            spatial: crate::config::CRCL_CONFIG,
            reference: match settings.recording.format {
                RecordingFormat::Wav => ReferenceFormat::Wav,
                RecordingFormat::Flac => ReferenceFormat::Flac(flac),
            },
            capture: CaptureParameters {
                pdm_clock_hz: resolved.microphone_clock_hz,
                sinc_order: profile.capture.sinc_filter.order(),
                decimation: resolved.decimation,
                cic_scale: profile.capture.cic_scale as u8,
                hpf_enabled: profile.capture.high_pass_filter,
                pcm_shift: 8,
                gain_tenths_db: profile.capture.cic_scale.gain_tenths_db(),
                origin_ticks: Some(|| MICROPHONES.state().started_at_ticks),
            },
            calibration_id: None,
        },
        HexaphonicBuffers {
            pcm: SPATIAL_PCM.take(),
            spatial_output: SPATIAL_OUTPUT.take(),
            reference_pcm: FLAC_PCM.take(),
            reference_output: FLAC_FRAME.take()
        },
    ));
    unwrap!(aardwolf_common::recording::Session::new(recorder))
}

impl RuntimeRecorder {
    pub fn new(storage: &'static SharedStorage, node: u32, metadata: Metadata) -> Self {
        use core::fmt::Write;
        let mut device = heapless::String::<32>::new();
        unwrap!(write!(device, "{node:08x}"));
        let metadata = unwrap!(metadata.with_device_id(&device));
        let settings = super::super::configuration::settings();
        match settings.audio.channel_count {
            4 => Self::Quad(paired(storage, metadata)),
            6 => Self::Hex(paired(storage, metadata)),
            1 => {
                let mut recorder = unwrap!(AudioRecorder::new_flac_with_buffers(
                    &AUDIO,
                    RecorderStorage::new(storage),
                    metadata,
                    AudioRecorderConfig {
                        recording_seconds: crate::config::SEGMENT_SECONDS,
                        storage_layout: StorageLayout::HourlyFolders
                    },
                    raylar_flac_encoder_service::Config {
                        sample_rate_hz: settings.audio.sampling_rate_hz,
                        ..crate::config::FLAC_CONFIG
                    },
                    FLAC_FRAME.take(),
                    FLAC_PCM.take(),
                ));
                recorder
                    .set_format(settings.recording.format)
                    .expect("validated stopped format");
                Self::Mono(recorder)
            }
            _ => unreachable!("validated startup channel count"),
        }
    }
    pub async fn start_at(&mut self, utc: UtcTimestamp) -> Result<(), Error> {
        match self {
            Self::Mono(r) => r.start_at(utc).await,
            Self::Quad(r) => r.start_at(utc).await,
            Self::Hex(r) => r.start_at(utc).await,
        }
    }
    pub async fn record_next_with_source_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<RecorderProgress, Error> {
        match self {
            Self::Mono(r) => r.record_next_with_source_timeout(timeout).await,
            Self::Quad(r) => r.record_next_with_source_timeout(timeout).await,
            Self::Hex(r) => r.record_next_with_source_timeout(timeout).await,
        }
    }
    pub async fn stop(&mut self) -> Result<(), Error> {
        match self {
            Self::Mono(r) => r.stop().await,
            Self::Quad(r) => r.stop().await,
            Self::Hex(r) => r.stop().await,
        }
    }
    pub fn take_gap(&mut self) -> Option<aardwolf_common::recording::Gap> {
        match self {
            Self::Mono(_) => None,
            Self::Quad(r) => r.take_gap(),
            Self::Hex(r) => r.take_gap(),
        }
    }
    pub fn take_lifecycle_metrics(&mut self) -> LifecycleMetrics {
        match self {
            Self::Mono(_) => LifecycleMetrics::default(),
            Self::Quad(r) => r.take_lifecycle_metrics(),
            Self::Hex(r) => r.take_lifecycle_metrics(),
        }
    }
}
