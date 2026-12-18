//! Board-specific diagnostic sinks; CPU measurement is shared.
pub use aardwolf::cpu::{reset_poll_peak, MAX_POLL_US};
use core::sync::atomic::Ordering;
use embassy_time::{Duration, Ticker};
#[embassy_executor::task]
pub async fn cpu_task() -> ! {
    let mut previous = aardwolf::cpu::reset();
    let mut previous_sd = (
        crate::sd::WRITES.load(Ordering::Relaxed),
        crate::sd::WRITE_BLOCKS.load(Ordering::Relaxed),
    );
    let mut windows = 0u32;
    let mut ticker = Ticker::every(Duration::from_secs(if cfg!(any(feature = "bench-l4-32k", feature = "bench-l4-minute", feature = "test-l4-32k-quad")) { 1 } else { 60 }));
    loop {
        ticker.next().await;
        if crate::streams::STOP_LOG.load(Ordering::Relaxed) {
            continue;
        }
        let sample = aardwolf::cpu::sample(&mut previous);
        let usage = sample.permille;
        let active = sample.active_ms * 1000;
        let idle = sample.idle_ms * 1000;
        let elapsed = sample.window_ms * 1000;
        #[cfg(any(feature = "bench-l4-32k", feature = "bench-l4-minute", feature = "test-l4-32k-quad"))]
        defmt::info!("L4 BENCH CPU active_ms={} idle_ms={} window_ms={} recording={} published_frames={} closed={} dma_rejoins={} dma_silence_frames={} retention_silence_frames={}",
            sample.active_ms, sample.idle_ms, sample.window_ms,
            crate::ARMED.load(Ordering::Relaxed) && crate::audio::PUBLISHED_BLOCKS.load(Ordering::Relaxed) > 0,
            crate::audio::PUBLISHED_SAMPLES.load(Ordering::Relaxed) / u32::from(crate::configuration::channels()),
            crate::streams::CLOSED.load(Ordering::Relaxed),
            crate::audio::DMA_RECOVERIES.load(Ordering::Relaxed),
            crate::audio::DMA_SILENCE_FRAMES.load(Ordering::Relaxed),
            crate::RETENTION_SILENCE_FRAMES.load(Ordering::Relaxed));
        #[cfg(not(any(feature = "bench-l4-32k", feature = "bench-l4-minute", feature = "test-l4-32k-quad")))]
        crate::streams::log(format_args!("cpu {}", sample));
        #[cfg(any(feature = "bench-l4-32k", feature = "bench-l4-minute", feature = "test-l4-32k-quad"))]
        crate::streams::log(format_args!("cpu usage={}.{}% active_ms={} idle_ms={} window_ms={} cadence_s=1 basis=executors", sample.permille / 10, sample.permille % 10, sample.active_ms, sample.idle_ms, sample.window_ms));
        windows += 1;
        if cfg!(any(feature = "bench-l4-32k", feature = "bench-l4-minute", feature = "test-l4-32k-quad")) && windows % 60 != 0 {
            continue;
        }
        let sd_now = (
            crate::sd::WRITES.load(Ordering::Relaxed),
            crate::sd::WRITE_BLOCKS.load(Ordering::Relaxed),
        );
        let writes = sd_now.0.wrapping_sub(previous_sd.0);
        let blocks = sd_now.1.wrapping_sub(previous_sd.1);
        previous_sd = sd_now;
        let dma_silence = crate::audio::DMA_SILENCE_FRAMES.load(Ordering::Relaxed);
        let retention_silence = crate::RETENTION_SILENCE_FRAMES.load(Ordering::Relaxed);
        defmt::info!("L4 SD IO writes_delta={} blocks_delta={} batch_bytes={} dma_silence_frames={} retention_silence_frames={}",
            writes, blocks, crate::streams::WRITE_BUFFER_BYTES, dma_silence, retention_silence);
        crate::streams::log(format_args!(
            "sd_io writes={} blocks={} batch={} dma_silence={} retention_silence={}",
            writes, blocks, crate::streams::WRITE_BUFFER_BYTES, dma_silence, retention_silence));
        let log = crate::LOGGING.stats();
        crate::streams::log(format_args!(
            "health log_dropped={} log_truncated={} log_errors={} queue_max={} append_us={} copy_us={} codec_max_us={}",
            log.dropped_messages, log.truncated_messages, log.write_failures, log.maximum_queue_depth,
            crate::streams::MAX_APPEND_US.load(Ordering::Relaxed), crate::audio::MAX_COPY_US.load(Ordering::Relaxed), crate::MAX_CODEC_US.load(Ordering::Relaxed)));
        #[cfg(not(feature = "mono"))]
        {
            crate::streams::log(format_args!(
                "audio_dma backlog_words={} irq_jitter_us={} heap_used={} heap_free={} channels=4 producer=TIM6_DAC",
                crate::audio::MAX_DMA_BACKLOG.load(Ordering::Relaxed),
                crate::audio::MAX_IRQ_JITTER_US.load(Ordering::Relaxed),crate::HEAP.used(),crate::HEAP.free()
            ));
            defmt::info!(
                "L4 QUAD DMA backlog_words={} irq_jitter_us={} heap_used={} heap_free={}",
                crate::audio::MAX_DMA_BACKLOG.load(Ordering::Relaxed),
                crate::audio::MAX_IRQ_JITTER_US.load(Ordering::Relaxed),
                crate::HEAP.used(),
                crate::HEAP.free()
            );
        }
        defmt::info!("AARDWOLF L4 CPU executor_permille={} active_ms={} idle_ms={} window_ms={} log_dropped={} log_truncated={} log_errors={} codec_max_us={} poll_max_us={}",
            usage, active / 1000, idle / 1000, elapsed / 1000, log.dropped_messages, log.truncated_messages, log.write_failures, crate::MAX_CODEC_US.load(Ordering::Relaxed), MAX_POLL_US.load(Ordering::Relaxed));
    }
}
