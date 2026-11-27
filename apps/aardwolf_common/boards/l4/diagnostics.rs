//! Board-specific diagnostic sinks; CPU measurement is shared.
pub use aardwolf_common::cpu::{reset_poll_peak, MAX_POLL_US};
use core::sync::atomic::Ordering;
use embassy_time::{Duration, Ticker};
#[embassy_executor::task]
pub async fn cpu_task() -> ! {
    let mut previous = aardwolf_common::cpu::reset();
    let mut ticker = Ticker::every(Duration::from_secs(60));
    loop {
        ticker.next().await;
        if crate::streams::STOP_LOG.load(Ordering::Relaxed) {
            continue;
        }
        let sample = aardwolf_common::cpu::sample(&mut previous);
        let usage = sample.permille;
        let active = sample.active_ms * 1000;
        let idle = sample.idle_ms * 1000;
        let elapsed = sample.window_ms * 1000;
        crate::streams::log(format_args!("cpu {}", sample));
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
