#![no_std]
#![no_main]

#[path = "../storage/common.rs"]
#[allow(dead_code)]
mod common;

use aardwolf_common::rpc::{invoke, Context};
use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering};
use defmt::{info, unwrap};
use embassy_executor::Spawner;
use embassy_stm32::dma::Channel;
use embassy_time::{Duration, Instant, Timer, TICK_HZ};
use raylar_audio_recorder_service::rpc::RecordingFormat;
use raylar_audio_recorder_service::{
    AudioRecorder, AudioRecorderConfig, FlacConfig, FlacPrediction, MetadataSource,
    RecordingMetadata,
};
use raylar_audio_service::{
    decimation::PcmFilter, stm32::Stm32AudioControl, QualityProfile, RATES,
};
use raylar_audiosource::{AudioFormat, AudioSource, ReaderStart};
use raylar_board_v1p0::Board;
use raylar_drivers::mic_array::stm32::{MonoPins, Stm32MonoMicrophoneDriver};
use raylar_drivers::mic_array::{MicrophoneMode, MicrophoneResources};
use raylar_rpc_service::{Error, RpcType, Value};
use raylar_storage_service::{StorageLayout, StorageService, UtcClock};
use raylar_time_service::UtcTimestamp;
use {defmt_rtt as _, panic_probe as _};

embassy_stm32::bind_interrupts!(struct MicIrqs {
    GPDMA1_CHANNEL0 => raylar_drivers::mic_array::stm32::Dma0TimestampHandler,
        embassy_stm32::dma::InterruptHandler<embassy_stm32::peripherals::GPDMA1_CH0>;
});

const DMA: usize = 4096;
// Cold SD file creation can stall for >1 s. Retain four seconds even at 96 kHz,
// including the independent verification reader's samples during that stall.
const CAPACITY: usize = 96_000 * 4;
const FNV_OFFSET: u32 = 2166136261;
#[global_allocator]
static HEAP: embedded_alloc::LlffHeap = embedded_alloc::LlffHeap::empty();
static MICROPHONES: MicrophoneResources<DMA, 2> = MicrophoneResources::new();
static AUDIO: AudioSource<CAPACITY, 2> =
    AudioSource::new(AudioFormat::new(32_000, 1, TICK_HZ as u32));
static ERRORS: AtomicU32 = AtomicU32::new(0);
static OUTPUT: static_cell::StaticCell<[u8; 8224]> = static_cell::StaticCell::new();
static PCM: static_cell::StaticCell<[i32; 2048]> = static_cell::StaticCell::new();

#[derive(Clone, Copy)]
struct LaboratoryTime(i64);
impl UtcClock for LaboratoryTime {
    fn current_utc(&self) -> Option<UtcTimestamp> {
        UtcTimestamp::new(self.0, 0)
    }
}
impl MetadataSource for LaboratoryTime {
    fn snapshot(&self) -> Option<RecordingMetadata> {
        let mut metadata = RecordingMetadata::new(UtcTimestamp::new(self.0, 0)?);
        let _ = metadata.device_id.push_str("rpc-audio-bench-host-time");
        Some(metadata)
    }
}

fn hash(mut value: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        value = (value ^ u32::from(byte)).wrapping_mul(16777619);
    }
    value
}

async fn stopped() {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !MICROPHONES.is_stopped() {
        assert!(Instant::now() < deadline, "capture did not stop");
        Timer::after_millis(5).await;
    }
}

#[embassy_executor::main]
async fn main(spawner: Spawner) -> ! {
    unsafe {
        embedded_alloc::init!(HEAP, 16 * 1024);
    }
    let board = Board::new(embassy_stm32::init(common::mcu_config()));
    let pdm = board.pdm_mic_array;
    let initial = unwrap!(QualityProfile::new(32_000, MicrophoneMode::Mono));
    let driver = unwrap!(Stm32MonoMicrophoneDriver::new(
        MonoPins {
            cck0: pdm.cck0,
            sd0: pdm.sd0
        },
        Channel::new(pdm.dma.ch0, MicIrqs),
        &MICROPHONES,
        initial.capture
    ));
    MICROPHONES.set_enabled(false);
    spawner.spawn(unwrap!(capture(driver)));
    spawner.spawn(unwrap!(forward()));
    let mut backend = common::storage_driver(board.sd).await;
    let epoch: i64 = option_env!("RPC_AUDIO_EPOCH")
        .unwrap_or("1796032800")
        .parse()
        .unwrap();
    let mut audio = Stm32AudioControl::new(&AUDIO, &MICROPHONES, MicrophoneMode::Mono);
    let output = OUTPUT.init([0; 8224]);
    let pcm = PCM.init([0; 2048]);
    info!(
        "RPC AUDIO START epoch={} seconds_per_rate=60 rates=7 time=host_laboratory",
        epoch
    );
    for (index, rate) in RATES.into_iter().enumerate() {
        stopped().await;
        let mut context = Context {
            audio: Some(&mut audio),
            recording: None,
        };
        assert!(invoke("audio.set_sampling_rate", &[Value::U32(rate)], &mut context).is_ok());
        let plan = unwrap!(QualityProfile::new(rate, MicrophoneMode::Mono));
        let resolved = unwrap!(raylar_drivers::mic_array::stm32::resolve_config(
            plan.capture
        ));
        assert_eq!(
            resolved.actual_sample_rate_hz / u32::from(plan.software_decimation),
            rate
        );
        info!(
            "RPC AUDIO PROFILE rate={} capture={} pdm={} cic={} sinc=5 reshape=4 fir={} scale={}",
            rate,
            resolved.actual_sample_rate_hz,
            resolved.microphone_clock_hz,
            resolved.decimation,
            plan.software_decimation,
            plan.capture.cic_scale.bits()
        );
        assert!(invoke("audio.set_enabled", &[Value::Bool(true)], &mut context).is_ok());
        assert!(matches!(
            invoke("audio.set_sampling_rate", &[Value::U32(rate)], &mut context),
            Err(Error::ServiceUnavailable { .. })
        ));
        Timer::after_secs(1).await; // Settle the microphone, HPF and FIR before keeping samples.
        let utc = LaboratoryTime(epoch + index as i64 * 120);
        let mut storage = unwrap!(StorageService::<_, _, 512, 1, 16384>::new(backend, utc));
        if index == 0 {
            unwrap!(storage.mount().await);
        }
        let capture_errors = ERRORS.load(Ordering::Relaxed);
        {
            let mut recorder = unwrap!(
                AudioRecorder::<_, _, CAPACITY, 2, 8224, 2048>::new_flac_with_buffers(
                    &AUDIO,
                    &mut storage,
                    utc,
                    AudioRecorderConfig {
                        recording_seconds: 60,
                        storage_layout: StorageLayout::Flat
                    },
                    FlacConfig {
                        sample_rate_hz: rate,
                        bits_per_sample: 24,
                        block_samples: 2048,
                        prediction: FlacPrediction::Fixed(1)
                    },
                    &mut *output,
                    &mut *pcm
                )
            );
            let mut context = Context {
                audio: None,
                recording: Some(&mut recorder),
            };
            assert!(invoke(
                "recording.set_format",
                &[RecordingFormat::Flac.into_value()],
                &mut context
            )
            .is_ok());
            let mut verifier = unwrap!(AUDIO.register(ReaderStart::Latest));
            unwrap!(recorder.start_at(utc.current_utc().unwrap()).await);
            let began = Instant::now();
            let mut samples = 0usize;
            let mut checksum = FNV_OFFSET;
            let mut logged_seconds = 0;
            loop {
                let progress = unwrap!(
                    recorder
                        .record_next_with_source_timeout(Duration::from_secs(3))
                        .await
                );
                assert_eq!(progress.dropped_samples, 0);
                let consumed = unwrap!(verifier.read(progress.pcm_samples, |chunk| {
                    for value in chunk.first.iter().chain(chunk.second) {
                        checksum = hash(checksum, &value.to_le_bytes());
                    }
                    chunk.len()
                }));
                assert_eq!(consumed.consumed_samples, progress.pcm_samples);
                assert_eq!(consumed.dropped_since_last_read, 0);
                samples += progress.pcm_samples;
                let seconds = samples / rate as usize;
                if seconds >= logged_seconds + 10 {
                    info!(
                        "RPC AUDIO PROGRESS rate={} seconds={} errors={}",
                        rate,
                        seconds,
                        ERRORS.load(Ordering::Relaxed)
                    );
                    logged_seconds = seconds;
                }
                if progress.rotated {
                    break;
                }
            }
            unwrap!(recorder.stop().await);
            assert_eq!(samples, rate as usize * 60);
            assert_eq!(ERRORS.load(Ordering::Relaxed), capture_errors);
            let elapsed = began.elapsed().as_millis();
            assert!(
                (58_500..=61_500).contains(&elapsed),
                "recording clock mismatch"
            );
            info!(
                "RPC AUDIO RECORDED rate={} samples={} elapsed_ms={} pcm_fnv32={=u32:08x}",
                rate, samples, elapsed, checksum
            );
        }
        assert!(invoke(
            "audio.set_enabled",
            &[Value::Bool(false)],
            &mut Context {
                audio: Some(&mut audio),
                recording: None
            }
        )
        .is_ok());
        stopped().await;
        backend = storage.into_inner();
        export(&mut backend, rate, utc.0).await;
        info!("RPC AUDIO RATE PASS rate={}", rate);
    }
    info!("RPC AUDIO ALL PASS rates=7 seconds=420");
    loop {
        Timer::after_secs(5).await;
    }
}

#[embassy_executor::task]
async fn capture(driver: Stm32MonoMicrophoneDriver<'static, DMA, 2>) -> ! {
    driver.run().await
}

#[embassy_executor::task]
async fn forward() -> ! {
    let mut frames = unwrap!(MICROPHONES.frame_receiver());
    let mut origin = 0;
    let mut previous = 0;
    let mut produced = 0u64;
    let mut decimator = PcmFilter::new(&unwrap!(QualityProfile::new(32_000, MicrophoneMode::Mono)));
    let mut converted = [0; DMA / 2];
    loop {
        let state = frames.changed().await;
        if !state.running || state.sequence == 0 {
            continue;
        }
        if state.started_at_ticks != origin {
            origin = state.started_at_ticks;
            previous = 0;
            produced = 0;
            let plan = unwrap!(QualityProfile::new(
                AUDIO.format().sample_rate_hz,
                MicrophoneMode::Mono
            ));
            decimator = PcmFilter::new(&plan);
        }
        let fault_mask = (1 << 1)
            | (1 << 11)
            | if state.completed_at_ticks.saturating_sub(origin) > TICK_HZ {
                1 << 9
            } else {
                0
            };
        if state.error.is_some()
            || state.sequence != previous + 1
            || state.filter_status & fault_mask != 0
        {
            ERRORS.fetch_add(1, Ordering::Relaxed);
            defmt::error!(
                "RPC AUDIO CAPTURE ERROR sequence={} previous={} status={=u32:08x}",
                state.sequence,
                previous,
                state.filter_status
            );
        }
        previous = state.sequence;
        let frame = MICROPHONES.frame(state);
        let mut count = 0;
        for &value in frame.active_channels()[0] {
            if let Some(value) = decimator.push((value as i32) >> 8) {
                converted[count] = value;
                count += 1;
            }
        }
        let ticks = origin + produced * TICK_HZ / u64::from(AUDIO.format().sample_rate_hz);
        unwrap!(AUDIO.write(&converted[..count], ticks));
        produced += count as u64;
    }
}

async fn export(backend: &mut common::BoardStorageBackend, rate: u32, utc: i64) {
    let mut path = heapless::String::<64>::new();
    unwrap!(write!(path, "/aud_{utc}.flac"));
    let handle = unwrap!(backend.inner_mut().open_for_read(&path).await);
    info!("RPC AUDIO FILE BEGIN rate={} path={}", rate, path.as_str());
    let mut buffer = [0; 1024];
    let mut offset = 0;
    let mut checksum = FNV_OFFSET;
    loop {
        let length = unwrap!(backend.inner_mut().read(handle, &mut buffer).await);
        if length == 0 {
            break;
        }
        checksum = hash(checksum, &buffer[..length]);
        info!(
            "RPC AUDIO DATA rate={} offset={} bytes={=[u8]:x}",
            rate,
            offset,
            &buffer[..length]
        );
        offset += length;
        Timer::after_millis(1).await;
    }
    unwrap!(backend.inner_mut().close_read(handle));
    info!(
        "RPC AUDIO FILE END rate={} bytes={} fnv32={=u32:08x}",
        rate, offset, checksum
    );
}
