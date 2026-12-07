//! Runtime codecs share the same static workspaces across capture epochs.
use super::*;
use raylar_audio_recorder_service::{
    AudioRecorderConfig, CaptureParameters, HexaphonicBuffers, HexaphonicConfig, ReferenceFormat,
};
use raylar_storage_service::StorageLayout;

pub type RuntimeRecorder = aardwolf::recording::RuntimeRecorder<
    'static,
    RecorderStorage,
    TimeMetadataSource<'static, 4, 8>,
    CAPACITY,
    2,
    FLAC_BYTES,
    FLAC_SAMPLES,
>;

pub fn config(format: AudioFormat) -> HexaphonicConfig {
    let profile = QualityProfile::new(
        format.sample_rate_hz,
        if format.channels == 1 {
            MicrophoneMode::Mono
        } else {
            MicrophoneMode::Hexaphonic
        },
    )
    .expect("validated runtime format");
    let resolved = unwrap!(raylar_drivers::mic_array::stm32::resolve_config(
        profile.capture
    ));
    HexaphonicConfig {
        recorder: AudioRecorderConfig {
            recording_seconds: crate::config::SEGMENT_SECONDS,
            storage_layout: StorageLayout::HourlyFolders,
        },
        spatial: crate::config::CRCL_CONFIG,
        reference: ReferenceFormat::Flac(raylar_flac_encoder_service::Config {
            sample_rate_hz: format.sample_rate_hz,
            ..crate::config::FLAC_CONFIG
        }),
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
    }
}

pub fn new(
    storage: &'static SharedStorage,
    node: u32,
    metadata: TimeMetadataSource<'static, 4, 8>,
) -> RuntimeRecorder {
    use core::fmt::Write;
    let mut device = heapless::String::<32>::new();
    unwrap!(write!(device, "{node:08x}"));
    let metadata = unwrap!(metadata.with_device_id(&device));
    unwrap!(RuntimeRecorder::new(
        &AUDIO,
        RecorderStorage::new(storage),
        metadata,
        config(AUDIO.format()),
        HexaphonicBuffers {
            pcm: SPATIAL_PCM.take(),
            spatial_output: SPATIAL_OUTPUT.take(),
            reference_pcm: FLAC_PCM.take(),
            reference_output: FLAC_FRAME.take(),
        }
    ))
}
