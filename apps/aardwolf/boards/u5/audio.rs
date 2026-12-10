use crate::{
    common, policy,
    power::ACTIVITY,
    storage::{RecorderStorage, SharedStorage, STORAGE_FLAGS},
    LOCATION,
};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use defmt::{error, unwrap};
use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, Timer};
use raylar_audio_recorder_service::{flac_frame_capacity, AudioRecorderError, TimeMetadataSource};
use raylar_audio_service::QualityProfile;
use raylar_audiosource::{AudioFormat, AudioSource};
use raylar_board_v1p0::{PdmMicArray, PdmMicDma};
use raylar_drivers::mic_array::stm32::{DmaChannels, Pins, Stm32MicrophoneDriver};
use raylar_drivers::mic_array::{MicrophoneMode, MicrophoneResources};
use raylar_drivers::storage::StorageError;
use raylar_logging_service::{
    error as log_error, info as log_info, warn as log_warn, LoggerHandle,
};
use raylar_storage_service::StorageServiceError;
use raylar_time_service::UtcTimestamp;
use static_cell::ConstStaticCell;
mod health;
mod recorder;

const HALF_SAMPLES: usize = 1_600;
const DMA_SAMPLES: usize = HALF_SAMPLES * 2;
const FLAC_SAMPLES: usize = crate::config::FLAC_BLOCK_SAMPLES;
const FLAC_BYTES: usize = flac_frame_capacity(FLAC_SAMPLES);
static FLAC_PCM: ConstStaticCell<[i32; FLAC_SAMPLES]> = ConstStaticCell::new([0; FLAC_SAMPLES]);
static FLAC_FRAME: ConstStaticCell<[u8; FLAC_BYTES]> = ConstStaticCell::new([0; FLAC_BYTES]);
// Two seconds at the admitted maximum scalar rate; divisible by 1, 4 and 6.
// Leave room for boot-future construction and interrupt stack headroom.
pub const CAPACITY: usize = 192_000;
static SPATIAL_PCM: ConstStaticCell<[i32; crate::config::CRCL_BLOCK_FRAMES * 6]> =
    ConstStaticCell::new([0; crate::config::CRCL_BLOCK_FRAMES * 6]);
static SPATIAL_OUTPUT: ConstStaticCell<[u8; crate::config::CRCL_CONFIG.workspace_capacity()]> =
    ConstStaticCell::new([0; crate::config::CRCL_CONFIG.workspace_capacity()]);
pub static CONTROL: aardwolf::audio_control::ScheduledAudio =
    aardwolf::audio_control::ScheduledAudio::new(
        aardwolf::configuration::Capabilities::U5,
        crate::config::FLAC_CONFIG.sample_rate_hz,
        crate::config::AUDIO_CHANNELS,
    );
static APPLIED_REVISION: AtomicU32 = AtomicU32::new(0);
fn profile() -> QualityProfile {
    let format = AUDIO.format();
    QualityProfile::new(
        format.sample_rate_hz,
        if format.channels == 1 {
            MicrophoneMode::Mono
        } else {
            MicrophoneMode::Hexaphonic
        },
    )
    .expect("validated startup profile")
}
pub static MICROPHONES: MicrophoneResources<DMA_SAMPLES> = MicrophoneResources::new();
static AUDIO: AudioSource<CAPACITY, 2> = AudioSource::new(AudioFormat::new(
    crate::config::FLAC_CONFIG.sample_rate_hz,
    crate::config::AUDIO_CHANNELS,
    1_000_000,
));
static RECORDING: AtomicBool = AtomicBool::new(false);

/// Live RPC adapter. The capture owner still enforces power/storage policy.
pub fn set_enabled(enabled: bool) -> raylar_rpc_service::ControlResult {
    use raylar_audio_service::AudioControl;
    (&CONTROL).set_enabled(enabled)
}
pub fn recording_active() -> bool {
    RECORDING.load(Ordering::Relaxed)
}
/// Historical dropped scalar samples, separate from event counts.
pub static AUDIO_LOSSES: AtomicU32 = AtomicU32::new(0);
pub static AUDIO_PACKETS: AtomicU32 = AtomicU32::new(0);
pub static AUDIO_ERRORS: AtomicU32 = AtomicU32::new(0);
pub static CAPTURE_RESTARTS: AtomicU32 = AtomicU32::new(0);
pub static CAPTURE_MISSING_FRAMES: AtomicU32 = AtomicU32::new(0);
pub static AUDIO_FRAMES_ENCODED: AtomicU32 = AtomicU32::new(0);
pub static AUDIO_WARNING: AtomicBool = AtomicBool::new(false);
static AUDIO_PROGRESS_MS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "bench-u5-matrix")]
static MATRIX_PEAK_BACKLOG: AtomicU32 = AtomicU32::new(0);
pub fn recording_warning() -> bool {
    AUDIO_WARNING.load(Ordering::Relaxed)
        || (recording_active()
            && (Instant::now().as_millis() as u32)
                .wrapping_sub(AUDIO_PROGRESS_MS.load(Ordering::Relaxed))
                > 5_000)
}
pub fn capture_allowed() -> bool {
    !aardwolf::safe_removal::REMOVAL.requested()
        && CONTROL.request().enabled
        && CONTROL.request().revision == APPLIED_REVISION.load(Ordering::Relaxed)
        && STORAGE_FLAGS.load(Ordering::Relaxed)
            & (raylar_radio_service::heartbeat_v4::STORAGE_FULL
                | raylar_radio_service::heartbeat_v4::STORAGE_UNAVAILABLE
                | raylar_radio_service::heartbeat_v4::AUDIO_FAULT)
            == 0
}
type Log = LoggerHandle<'static, 384, 32>;

pub fn start(
    spawner: Spawner,
    mic: PdmMicArray<'static>,
    storage: &'static SharedStorage,
    node: u32,
    boot: u16,
    log: Log,
) {
    let settings = super::configuration::settings().audio;
    CONTROL.initialize(settings);
    if !settings.enabled && !super::configuration::schedule_enabled() {
        return;
    }
    aardwolf::safe_removal::REMOVAL.audio_started();
    AUDIO
        .reconfigure_stopped(AudioFormat::new(
            settings.sampling_rate_hz,
            settings.channel_count,
            1_000_000,
        ))
        .expect("no readers before audio startup");
    start_array(spawner, mic, storage, node, boot, log);
}

fn storage_is_full<E>(error: &AudioRecorderError<StorageServiceError<StorageError<E>>>) -> bool {
    matches!(
        error,
        AudioRecorderError::Storage(StorageServiceError::OutOfSpace)
            | AudioRecorderError::Storage(StorageServiceError::Backend(StorageError::OutOfSpace))
    )
}

fn start_array(
    spawner: Spawner,
    mic: PdmMicArray<'static>,
    storage: &'static SharedStorage,
    node: u32,
    boot: u16,
    log: Log,
) {
    let PdmMicArray {
        cck0,
        sd0,
        cck1,
        sd1,
        sd2,
        sd3,
        dma:
            PdmMicDma {
                ch0,
                ch1,
                ch2,
                ch3,
                ch4,
                ch5,
            },
        ..
    } = mic;
    let driver = unwrap!(Stm32MicrophoneDriver::new(
        Pins {
            cck0,
            sd0,
            cck1,
            sd1,
            sd2,
            sd3
        },
        DmaChannels {
            ch0: embassy_stm32::dma::Channel::new(ch0, crate::MicIrqs),
            ch1: embassy_stm32::dma::Channel::new(ch1, crate::MicIrqs),
            ch2: embassy_stm32::dma::Channel::new(ch2, crate::MicIrqs),
            ch3: embassy_stm32::dma::Channel::new(ch3, crate::MicIrqs),
            ch4: embassy_stm32::dma::Channel::new(ch4, crate::MicIrqs),
            ch5: embassy_stm32::dma::Channel::new(ch5, crate::MicIrqs),
        },
        &MICROPHONES,
        profile().capture
    ));
    MICROPHONES.set_enabled(ACTIVITY.try_get().unwrap_or_default().active() && capture_allowed());
    spawner.spawn(unwrap!(capture_array_task(driver)));
    spawner.spawn(unwrap!(forward_task(log)));
    spawner.spawn(unwrap!(recorder_task(storage, node, boot, log)));
}

#[embassy_executor::task]
async fn capture_array_task(driver: Stm32MicrophoneDriver<'static, DMA_SAMPLES>) -> ! {
    driver.run().await
}

#[embassy_executor::task]
async fn forward_task(log: Log) -> ! {
    let mut frames = unwrap!(MICROPHONES.frame_receiver());
    let mut previous = 0u64;
    let mut previous_origin = 0u64;
    let mut previous_fault = 0u32;
    let mut timeline = aardwolf::capture::Timeline::new();
    let mut revision = APPLIED_REVISION.load(Ordering::Relaxed);
    loop {
        let state = frames.changed().await;
        let applied = APPLIED_REVISION.load(Ordering::Relaxed);
        if revision != applied {
            revision = applied;
            previous = 0;
            previous_origin = 0;
            timeline.reset();
        }
        // A queued transition does not change the current epoch. Keep feeding
        // the in-flight encoder block until its owner can close storage and
        // stop DMA; the applied revision above resets the subsequent epoch.
        let profile = profile();
        let channel_count = AUDIO.format().channels as usize;
        let fault = MICROPHONES.capture_fault();
        if fault.count != previous_fault {
            previous_fault = fault.count;
            let _ = log_warn!(
                log,
                "capture fault count={} reasons={} dma_deltas={:?} status={} completed_ticks={} interval_ticks={} clock_error_ticks={}",
                fault.count,
                fault.reasons,
                fault.dma_deltas,
                fault.filter_status,
                fault.completed_at_ticks,
                fault.interval_ticks,
                fault.clock_error_ticks
            );
        }
        if state.running && state.started_at_ticks != 0 {
            if previous_origin != 0 && previous_origin != state.started_at_ticks {
                // A hardware restart has a new acquisition epoch; retain the
                // existing fail/close-prefix behavior for this unquantified loss.
                AUDIO.report_discontinuity(0);
                timeline.reset();
                CAPTURE_RESTARTS.fetch_add(1, Ordering::Relaxed);
                let _ = log_warn!(
                    log,
                    "capture restarted; unquantified epoch change closes current prefix"
                );
            }
            previous_origin = state.started_at_ticks;
        }
        if !state.running || state.sequence == 0 {
            previous = 0;
            continue;
        }
        if previous != 0 && state.sequence > previous + 1 {
            CAPTURE_MISSING_FRAMES.fetch_add(
                (state.sequence - previous - 1)
                    .saturating_mul(HALF_SAMPLES as u64)
                    .min(u32::MAX as u64) as u32,
                Ordering::Relaxed,
            );
            let _ = log_warn!(
                log,
                "microphone gap previous={} current={}",
                previous,
                state.sequence
            );
        }
        previous = state.sequence;
        if state.error.is_some() {
            AUDIO_ERRORS.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        // Continue publishing while the recorder waits for UTC or recovers.
        // AudioSource timestamps follow sample count, so gating writes here
        // would silently remove wall time from every later recording.
        let frame = MICROPHONES.frame(state);
        let channels = frame.active_channels();
        if channels.len() < channel_count {
            AUDIO_ERRORS.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        // MDF has already decimated and high-pass filtered every channel.
        // Only interleave and unpack signed 24-bit DMA words here.
        let length = channels[0].len() * channel_count;
        let ticks = state.started_at_ticks
            + (state.sequence - 1) * HALF_SAMPLES as u64 * 1_000_000
                / u64::from(profile.capture.sample_rate.hz());
        if AUDIO_PACKETS.load(Ordering::Relaxed) < 3 {
            defmt::info!(
                "audio hardware_filter=true channels={} rate={} input_frames={} output_scalars={}",
                channel_count,
                profile.output_rate_hz,
                channels[0].len(),
                length
            );
        }
        match timeline.publish(&AUDIO, length, ticks, |index| {
            (channels[index % channel_count][index / channel_count] as i32) >> 8
        }) {
            Err(_) => {
                AUDIO.report_discontinuity(0);
                timeline.reset();
                AUDIO_ERRORS.fetch_add(1, Ordering::Relaxed);
            }
            Ok(packet) => {
                #[cfg(feature = "bench-u5-matrix")]
                if RECORDING.load(Ordering::Relaxed) {
                    MATRIX_PEAK_BACKLOG
                        .fetch_max(AUDIO.maximum_reader_backlog() as u32, Ordering::Relaxed);
                }
                if packet.missing_frames != 0 {
                    let _ = log_warn!(log,"audio_gap reason=capture first_source_frame={} frames={} fill=zero_all_channels",packet.first_frame-packet.missing_frames,packet.missing_frames);
                }
                AUDIO_PACKETS.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

fn location_e7() -> Option<(i32, i32)> {
    let state = LOCATION.state();
    state
        .valid
        .then_some((state.latitude.degrees_e7, state.longitude.degrees_e7))
}

#[embassy_executor::task]
async fn recorder_task(storage: &'static SharedStorage, node: u32, boot: u16, log: Log) -> ! {
    let metadata = TimeMetadataSource::new(&common::TIME_RESOURCES)
        .with_node_id(node)
        .with_boot_id(u32::from(boot))
        .with_firmware_hash(env!("COMMON_FIRMWARE_ID"))
        .with_location_source(location_e7);
    let mut recorder = recorder::new(storage, node, metadata);
    let mut activity = unwrap!(ACTIVITY.receiver());
    loop {
        if aardwolf::safe_removal::REMOVAL.requested() {
            if STORAGE_FLAGS.load(Ordering::Relaxed) & raylar_radio_service::heartbeat_v4::AUDIO_FAULT != 0 {
                common::pending_forever().await;
            }
            // This is reached only after the active session's stop below.
            // stop finalizes headers, trims reservations to actual lengths and
            // awaits SD writes. It is safe before any file has been opened.
            if recorder.stop().await.is_err() {
                STORAGE_FLAGS.fetch_or(raylar_radio_service::heartbeat_v4::AUDIO_FAULT, Ordering::Relaxed);
                common::pending_forever().await;
            }
            MICROPHONES.set_enabled(false);
            while !MICROPHONES.is_stopped() {
                Timer::after_millis(1).await;
            }
            aardwolf::safe_removal::REMOVAL.audio_closed();
            common::pending_forever().await;
        }
        // A failed close/start leaves the existing fault policy in charge.
        // Never rebuild a recorder whose storage finalization did not succeed.
        if STORAGE_FLAGS.load(Ordering::Relaxed) & raylar_radio_service::heartbeat_v4::AUDIO_FAULT
            != 0
        {
            MICROPHONES.set_enabled(false);
            Timer::after_millis(250).await;
            continue;
        }
        let request = CONTROL.request();
        if request.revision != APPLIED_REVISION.load(Ordering::Relaxed) {
            // The schedule only queues requests. The owner finishes storage
            // operations, then waits for DMA to acknowledge stop before touching
            // the ring or rebuilding readers/codecs with the shared workspaces.
            MICROPHONES.set_enabled(false);
            while !MICROPHONES.is_stopped() {
                Timer::after_millis(1).await;
            }
            let request = CONTROL.request();
            if !CONTROL.runnable(request) {
                Timer::after_millis(50).await;
                continue;
            }
            let format = request.format();
            unwrap!(recorder.reconfigure_stopped(format, recorder::config(format)));
            unwrap!(MICROPHONES.configure_array_stopped(profile().capture));
            APPLIED_REVISION.store(request.revision, Ordering::Relaxed);
            let _ = log_info!(
                log,
                "audio reconfigured rate={} channels={} revision={} enabled={} new_file=true",
                request.rate,
                request.channels,
                request.revision,
                request.enabled
            );
        }
        if !ACTIVITY.try_get().unwrap_or_default().active() {
            RECORDING.store(false, Ordering::Relaxed);
            // Also wake for the physical safe-removal request while inactive.
            let _ = embassy_futures::select::select(activity.changed(), Timer::after_millis(20)).await;
            continue;
        }
        if !capture_allowed() {
            MICROPHONES.set_enabled(false);
            Timer::after_millis(250).await;
            continue;
        }
        MICROPHONES.set_enabled(true);
        let time = common::TIME_RESOURCES.time_state();
        let Ok(now) = time.system_to_utc_holdover(Instant::now()) else {
            Timer::after_secs(1).await;
            continue;
        };
        // A scheduled enable has already selected the current recording slot.
        // Waiting another minute here would turn a one-minute pause into two.
        let next = if super::configuration::schedule_enabled() {
            now.as_micros()
        } else {
            policy::next_minute(now.as_micros())
        };
        let Ok(start) = time.utc_to_system_holdover(UtcTimestamp::from_micros(next)) else {
            Timer::after_secs(1).await;
            continue;
        };
        while Instant::now() < start && !aardwolf::safe_removal::REMOVAL.requested() {
            Timer::at(start.min(Instant::now() + Duration::from_millis(20))).await;
        }
        if !ACTIVITY.try_get().unwrap_or_default().active() || !capture_allowed() {
            continue;
        }
        RECORDING.store(true, Ordering::Relaxed);
        AUDIO_PROGRESS_MS.store(Instant::now().as_millis() as u32, Ordering::Relaxed);
        match recorder.start_at(UtcTimestamp::from_micros(next)).await {
            Ok(()) => {
                let _ = log_info!(
                    log,
                    "audio started utc_us={} ticks={}",
                    next,
                    start.as_ticks()
                );
            }
            Err(error) => {
                RECORDING.store(false, Ordering::Relaxed);
                if !ACTIVITY.try_get().unwrap_or_default().active() {
                    MICROPHONES.set_enabled(false);
                }
                if !storage_is_full(&error) {
                    STORAGE_FLAGS.fetch_or(
                        raylar_radio_service::heartbeat_v4::AUDIO_FAULT,
                        Ordering::Relaxed,
                    );
                }
                let _ = log_info!(log, "audio start failed utc_us={} error={:?}", next, error);
                if !capture_allowed() {
                    MICROPHONES.set_enabled(false);
                }
                Timer::after_secs(1).await;
                continue;
            }
        }
        let mut metrics = health::Metrics::new();
        #[cfg(feature = "bench-u5-matrix")]
        let matrix_started = Instant::now();
        loop {
            let call_started = Instant::now();
            match recorder
                .record_next_with_source_timeout(Duration::from_secs(2))
                .await
            {
                Ok(progress) => {
                    if !metrics.observe(&progress, call_started, &mut recorder, log) {
                        break;
                    }
                }
                Err(error) => {
                    let recovering =
                        !ACTIVITY.try_get().unwrap_or_default().active() || !capture_allowed();
                    if !(recovering && matches!(error, AudioRecorderError::SourceTimeout)) {
                        AUDIO_WARNING.store(true, Ordering::Relaxed);
                    }
                    if let AudioRecorderError::Discontinuity { dropped_samples } = error {
                        AUDIO_ERRORS.fetch_add(1, Ordering::Relaxed);
                        AUDIO_LOSSES.fetch_add(
                            dropped_samples.min(u32::MAX as u64) as u32,
                            Ordering::Relaxed,
                        );
                        let _ = log_warn!(
                            log,
                            "audio discontinuity dropped={}; closed FLAC prefix",
                            dropped_samples
                        );
                        break;
                    }
                    if recovering && matches!(error, AudioRecorderError::SourceTimeout) {
                        let _ = log_info!(log, "audio source wait ended during capture pause");
                    } else {
                        let _ = log_error!(log, "audio write failed error={:?}", error);
                    }
                    if !storage_is_full(&error)
                        && !(recovering && matches!(error, AudioRecorderError::SourceTimeout))
                    {
                        AUDIO_ERRORS.fetch_add(1, Ordering::Relaxed);
                        STORAGE_FLAGS.fetch_or(
                            raylar_radio_service::heartbeat_v4::AUDIO_FAULT,
                            Ordering::Relaxed,
                        );
                    }
                    break;
                }
            }
            if !ACTIVITY.try_get().unwrap_or_default().active() || !capture_allowed() {
                break;
            }
            #[cfg(feature = "bench-u5-matrix")]
            if matrix_started.elapsed().as_secs()
                >= u64::from(super::configuration::matrix_profile()[5])
            {
                break;
            }
        }
        RECORDING.store(false, Ordering::Relaxed);
        if let Err(error) = recorder.stop().await {
            error!("audio close failed: {:?}", error);
            STORAGE_FLAGS.fetch_or(
                raylar_radio_service::heartbeat_v4::AUDIO_FAULT,
                Ordering::Relaxed,
            );
        }
        log_lifecycle(log, recorder.take_lifecycle_metrics());
        if !ACTIVITY.try_get().unwrap_or_default().active() || !capture_allowed() {
            MICROPHONES.set_enabled(false);
        }
        let _ = log_info!(
            log,
            "audio stopped losses={}",
            AUDIO_LOSSES.load(Ordering::Relaxed)
        );
        #[cfg(feature = "bench-u5-matrix")]
        {
            MICROPHONES.set_enabled(false);
            defmt::info!(
                "U5 MATRIX BUFFER producer_peak_scalars={} capacity_scalars={}",
                MATRIX_PEAK_BACKLOG.load(Ordering::Relaxed),
                CAPACITY
            );
            Timer::after_secs(3).await; // Drain the normal syslog/checkpoint path.
            defmt::info!("U5 MATRIX COMPLETE errors={} losses={} capture_restarts={} missing_capture_frames={} encoded_frames={} closed_files={} backend_bytes={} flags={}",
                AUDIO_ERRORS.load(Ordering::Relaxed), AUDIO_LOSSES.load(Ordering::Relaxed),
                CAPTURE_RESTARTS.load(Ordering::Relaxed), CAPTURE_MISSING_FRAMES.load(Ordering::Relaxed),
                AUDIO_FRAMES_ENCODED.load(Ordering::Relaxed),
                crate::storage::AUDIO_FILES_CLOSED.load(Ordering::Relaxed),
                crate::storage::AUDIO_BACKEND_BYTES.load(Ordering::Relaxed),
                STORAGE_FLAGS.load(Ordering::Relaxed));
            common::pending_forever().await;
        }
    }
}

fn log_lifecycle(log: Log, timing: raylar_audio_recorder_service::LifecycleMetrics) {
    if timing.open_max_us != 0 || timing.finish_max_us != 0 {
        let _ = log_info!(
            log,
            "audio lifecycle open_max_us={} finish_max_us={} final_ref_max_us={} backlog_before={} backlog_after={} first_sample_ticks={} first_source_frame={}",
            timing.open_max_us,
            timing.finish_max_us,
            timing.final_reference_max_us,
            timing.backlog_before_max_samples,
            timing.backlog_after_max_samples,
            timing.first_sample_ticks,
            timing.first_source_frame
        );
    }
}
