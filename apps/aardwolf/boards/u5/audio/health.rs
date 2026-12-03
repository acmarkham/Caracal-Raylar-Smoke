//! Recorder health and timing diagnostics, independent of task lifecycle.
use super::*;
use raylar_audio_recorder_service::RecorderProgress;
pub struct Metrics {
    metrics_started: Instant,
    last_encoded: Instant,
    healthy_frames: usize,
    call_max_us: u64,
    codec_max_us: u64,
    write_max_us: u64,
    backlog_max_samples: usize,
}
impl Metrics {
    pub fn new() -> Self {
        Self {
            metrics_started: Instant::now(),
            last_encoded: Instant::now(),
            healthy_frames: 0,
            call_max_us: 0,
            codec_max_us: 0,
            write_max_us: 0,
            backlog_max_samples: 0,
        }
    }
    pub fn observe(
        &mut self,
        progress: &RecorderProgress,
        call_started: Instant,
        recorder: &mut recorder::RuntimeRecorder,
        log: Log,
    ) -> bool {
        if let Some(gap) = recorder.take_gap() {
            let _ = log_warn!(log, "audio_gap {}", gap);
        }
        self.call_max_us = self.call_max_us.max(call_started.elapsed().as_micros());
        if progress.encoded_frames != 0 {
            AUDIO_FRAMES_ENCODED.fetch_add(progress.encoded_frames as u32, Ordering::Relaxed);
            self.last_encoded = Instant::now();
            AUDIO_PROGRESS_MS.store(self.last_encoded.as_millis() as u32, Ordering::Relaxed);
            self.healthy_frames = self.healthy_frames.saturating_add(progress.encoded_frames);
            if self.healthy_frames >= 32_000 {
                AUDIO_WARNING.store(false, Ordering::Relaxed);
            }
        } else if self.last_encoded.elapsed() > Duration::from_secs(5) {
            AUDIO_WARNING.store(true, Ordering::Relaxed);
            AUDIO_ERRORS.fetch_add(1, Ordering::Relaxed);
            let _ = log_warn!(
                            log,
                            "audio stalled no encoded frames for 5s; restarting backlog={} timestamp_error_ticks={}",
                            progress.backlog_samples,
                            AUDIO.timestamp_error_ticks()
                        );
            return false;
        }
        if AUDIO.timestamp_error_ticks().unsigned_abs() > 200_000 {
            AUDIO_WARNING.store(true, Ordering::Relaxed);
            AUDIO_ERRORS.fetch_add(1, Ordering::Relaxed);
            let _ = log_warn!(
                log,
                "audio timeline error_ticks={}; reanchoring source",
                AUDIO.timestamp_error_ticks()
            );
            AUDIO.report_discontinuity(0);
            return false;
        }
        self.codec_max_us = self.codec_max_us.max(progress.codec_elapsed_us);
        self.write_max_us = self.write_max_us.max(progress.storage_elapsed_us);
        self.backlog_max_samples = self.backlog_max_samples.max(progress.backlog_samples);
        if self.metrics_started.elapsed() >= Duration::from_secs(10) {
            defmt::info!("audio progress rate={} channels={} encoded_frames={} errors={} missing_capture_frames={} dropped_scalars={}",
                AUDIO.format().sample_rate_hz, AUDIO.format().channels,
                AUDIO_FRAMES_ENCODED.load(Ordering::Relaxed), AUDIO_ERRORS.load(Ordering::Relaxed),
                CAPTURE_MISSING_FRAMES.load(Ordering::Relaxed), AUDIO_LOSSES.load(Ordering::Relaxed));
            let _ = log_info!(
                            log,
                            "audio health encoded_frames={} backend_bytes={} closed_files={} dropped_scalars={} errors={} capture_restarts={} missing_capture_frames={} timestamp_error_ticks={} call_max_us={}",
                            AUDIO_FRAMES_ENCODED.load(Ordering::Relaxed),
                            crate::storage::AUDIO_BACKEND_BYTES.load(Ordering::Relaxed),
                            crate::storage::AUDIO_FILES_CLOSED.load(Ordering::Relaxed),
                            AUDIO_LOSSES.load(Ordering::Relaxed),
                            AUDIO_ERRORS.load(Ordering::Relaxed),
                            CAPTURE_RESTARTS.load(Ordering::Relaxed),
                            CAPTURE_MISSING_FRAMES.load(Ordering::Relaxed),
                            AUDIO.timestamp_error_ticks(),
                            self.call_max_us
                        );
            self.call_max_us = 0;
            let capture = MICROPHONES.state();
            let _ = log_info!(
                            log,
                            "audio capture sequence={} origin_ticks={} completed_ticks={} nominal_clock_error_ticks={} forwarded_packets={} backlog={}",
                            capture.sequence,
                            capture.started_at_ticks,
                            capture.completed_at_ticks,
                            capture.clock_error_ticks,
                            AUDIO_PACKETS.load(Ordering::Relaxed),
                            progress.backlog_samples
                        );
            log_lifecycle(log, recorder.take_lifecycle_metrics());
            let _ = log_info!(
                            log,
                            "audio timing codec_max_us={} write_max_us={} frame_budget_us={} backlog_max_samples={} source_capacity_samples={}",
                            self.codec_max_us,
                            self.write_max_us,
                            if super::super::configuration::settings().audio.channel_count == 1 { FLAC_SAMPLES as u64 } else { crate::config::CRCL_BLOCK_FRAMES as u64 } * 1_000_000
                                / u64::from(crate::configuration::settings().audio.sampling_rate_hz),
                            self.backlog_max_samples,
                            CAPACITY
                        );
            self.metrics_started = Instant::now();
            self.codec_max_us = 0;
            self.write_max_us = 0;
            self.backlog_max_samples = 0;
        }
        if progress.dropped_samples != 0 {
            AUDIO_LOSSES.fetch_add(
                progress.dropped_samples.min(u32::MAX as u64) as u32,
                Ordering::Relaxed,
            );
        }
        if progress.rotated {
            defmt::info!(
                "audio rotation rate={} channels={} dropped={}",
                AUDIO.format().sample_rate_hz,
                AUDIO.format().channels,
                progress.dropped_samples
            );
            let _ = log_info!(
                log,
                "audio rotated samples={} dropped={}",
                progress.pcm_samples,
                progress.dropped_samples
            );
        }
        true
    }
}
