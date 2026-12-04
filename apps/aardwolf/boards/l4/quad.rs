//! Bounded four-channel composition of the upstream paired recorder.
use crate::{streams, AUDIO, AUDIO_CAPACITY};
use aardwolf::*;
use raylar_audio_recorder_service::{
    AudioRecorderConfig, CaptureParameters, ChannelRecorder, HexaphonicBuffers, HexaphonicConfig,
    ReferenceFormat,
};
use static_cell::ConstStaticCell;
static PCM: ConstStaticCell<[i32; SPATIAL_BLOCK * 4]> =
    ConstStaticCell::new([0; SPATIAL_BLOCK * 4]);
static SPATIAL: ConstStaticCell<[u8; SPATIAL_ENCODE_BYTES]> =
    ConstStaticCell::new([0; SPATIAL_ENCODE_BYTES]);
static REFERENCE_PCM: ConstStaticCell<[i32; FLAC_BLOCK]> = ConstStaticCell::new([0; FLAC_BLOCK]);
static REFERENCE: ConstStaticCell<[u8; FLAC_ENCODE_BYTES]> =
    ConstStaticCell::new([0; FLAC_ENCODE_BYTES]);
type Paired = aardwolf::recording::Session<
    'static,
    streams::Recording,
    raylar_audio_recorder_service::TimeMetadataSource<'static, 2, 2>,
    AUDIO_CAPACITY,
    1,
    4,
>;
type Mono = raylar_audio_recorder_service::AudioRecorder<
    'static,
    streams::Recording,
    raylar_audio_recorder_service::TimeMetadataSource<'static, 2, 2>,
    AUDIO_CAPACITY,
    1,
    FLAC_ENCODE_BYTES,
    FLAC_BLOCK,
    raylar_audio_recorder_service::BorrowedBuffers<'static, FLAC_ENCODE_BYTES, FLAC_BLOCK>,
>;
pub enum Recorder {
    Mono(Mono),
    Quad(Paired),
}
type Error = raylar_audio_recorder_service::AudioRecorderError<streams::RecordError>;
impl Recorder {
    pub async fn start_at(&mut self, utc: raylar_time_service::UtcTimestamp) -> Result<(), Error> {
        match self {
            Self::Mono(r) => r.start_at(utc).await,
            Self::Quad(r) => r.start_at(utc).await,
        }
    }
    pub async fn stop(&mut self) -> Result<(), Error> {
        match self {
            Self::Mono(r) => r.stop().await,
            Self::Quad(r) => r.stop().await,
        }
    }
    pub async fn record_next_with_source_timeout(
        &mut self,
        timeout: embassy_time::Duration,
    ) -> Result<raylar_audio_recorder_service::RecorderProgress, Error> {
        match self {
            Self::Mono(r) => r.record_next_with_source_timeout(timeout).await,
            Self::Quad(r) => r.record_next_with_source_timeout(timeout).await,
        }
    }
    pub fn storage(&self) -> &streams::Recording {
        match self {
            Self::Mono(r) => r.storage(),
            Self::Quad(r) => r.storage(),
        }
    }
    pub fn storage_mut(&mut self) -> &mut streams::Recording {
        match self {
            Self::Mono(r) => r.storage_mut(),
            Self::Quad(r) => r.storage_mut(),
        }
    }
    pub fn take_gap(&mut self) -> Option<aardwolf::recording::Gap> {
        match self {
            Self::Mono(_) => None,
            Self::Quad(r) => r.take_gap(),
        }
    }
}
pub fn take_pcm() -> &'static mut [i32; SPATIAL_BLOCK * 4] {
    PCM.take()
}

/// Configuration finishes before the recorder is constructed. Reuse the PCM
/// workspace for JSON input instead of keeping a second 4 KiB boot buffer.
pub fn startup_bytes(pcm: &mut [i32; SPATIAL_BLOCK * 4]) -> &mut [u8] {
    // SAFETY: the unique mutable borrow covers the initialized i32 array;
    // every byte pattern is a valid i32, and the slice cannot outlive the loan.
    unsafe { core::slice::from_raw_parts_mut(pcm.as_mut_ptr().cast(), core::mem::size_of_val(pcm)) }
}

// Recorder construction happens after configuration; do not reserve its scratch
// on the main task's stack during JSON parsing and journal recovery as well.
#[inline(never)]
pub fn recorder(pcm: &'static mut [i32; SPATIAL_BLOCK * 4]) -> Recorder {
    let hardware = super::configuration::hardware_profile();
    let flac = raylar_audio_recorder_service::FlacConfig {
        sample_rate_hz: hardware.sample_rate_hz,
        ..config::FLAC_CONFIG
    };
    if super::configuration::channels() == 1 {
        return Recorder::Mono(
            raylar_audio_recorder_service::AudioRecorder::new_flac_with_buffers(
                &AUDIO,
                streams::Recording::new(),
                streams::metadata(),
                AudioRecorderConfig {
                    recording_seconds: SEGMENT_SECONDS,
                    storage_layout: raylar_storage_service::StorageLayout::HourlyFolders,
                },
                flac,
                REFERENCE.take(),
                REFERENCE_PCM.take(),
            )
            .unwrap(),
        );
    }
    let recorder = ChannelRecorder::new(
        &AUDIO,
        streams::Recording::new(),
        streams::metadata(),
        HexaphonicConfig {
            recorder: AudioRecorderConfig {
                recording_seconds: SEGMENT_SECONDS,
                storage_layout: raylar_storage_service::StorageLayout::HourlyFolders,
            },
            spatial: config::CRCL_CONFIG,
            reference: ReferenceFormat::Flac(flac),
            capture: CaptureParameters {
                pdm_clock_hz: caracal_evo::pcm::PDM_HZ,
                sinc_order: caracal_evo::pcm::SINC_ORDER as u8,
                decimation: hardware.fosr as u16,
                cic_scale: hardware.right_shift as u8,
                hpf_enabled: false,
                pcm_shift: 0,
                gain_tenths_db: 0,
                origin_ticks: None,
            },
            calibration_id: Some("Evo:PB12,PC7,PB6,PB10;rising"),
        },
        HexaphonicBuffers {
            pcm,
            spatial_output: SPATIAL.take(),
            reference_pcm: REFERENCE_PCM.take(),
            reference_output: REFERENCE.take(),
        },
    )
    .unwrap();
    Recorder::Quad(aardwolf::recording::Session::new(recorder).unwrap())
}

/// RNG is supplied by the existing 48 MHz PLLSAI1 clock. Poll only at boot.
pub fn boot_id(_rng: embassy_stm32::Peri<'static, embassy_stm32::peripherals::RNG>) -> u32 {
    use embassy_stm32::pac;
    pac::RCC.ahb2enr().modify(|w| w.set_rngen(true));
    pac::RNG.cr().modify(|w| w.set_rngen(true));
    let deadline = embassy_time::Instant::now() + embassy_time::Duration::from_millis(100);
    while !pac::RNG.sr().read().drdy() {
        defmt::assert!(
            embassy_time::Instant::now() < deadline,
            "L4 RNG unavailable"
        );
    }
    defmt::assert!(!pac::RNG.sr().read().cecs() && !pac::RNG.sr().read().secs());
    let value = pac::RNG.dr().read();
    pac::RNG.cr().modify(|w| w.set_rngen(false));
    pac::RCC.ahb2enr().modify(|w| w.set_rngen(false));
    value
}
