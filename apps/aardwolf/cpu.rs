//! Executor-union CPU accounting for both boards, including interrupt executors.
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use embassy_time::Instant;
static ENABLED: AtomicBool = AtomicBool::new(true);
static IDLE_OPEN: AtomicBool = AtomicBool::new(false);
static IDLE_START: AtomicU32 = AtomicU32::new(0);
static IDLE_TICKS: AtomicU32 = AtomicU32::new(0);
static POLL_START: AtomicU32 = AtomicU32::new(0);
static THREAD_EXECUTOR: AtomicU32 = AtomicU32::new(0);
static EXECUTOR_DEPTH: AtomicU32 = AtomicU32::new(0);
pub static MAX_POLL_US: AtomicU32 = AtomicU32::new(0);
pub static MAX_POLL_TASK: AtomicU32 = AtomicU32::new(0);

#[unsafe(export_name = "_embassy_trace_poll_start")]
fn poll_start(executor: u32) {
    // The first poll starts main, before main can create the audio executor.
    let _ = THREAD_EXECUTOR.compare_exchange(0, executor, Ordering::Relaxed, Ordering::Relaxed);
    cortex_m::interrupt::free(|_| {
        let depth = EXECUTOR_DEPTH.load(Ordering::Relaxed);
        EXECUTOR_DEPTH.store(depth + 1, Ordering::Relaxed);
        if depth == 0 && IDLE_OPEN.swap(false, Ordering::AcqRel) {
            IDLE_TICKS.fetch_add(
                (Instant::now().as_ticks() as u32).wrapping_sub(IDLE_START.load(Ordering::Relaxed)),
                Ordering::Relaxed,
            );
        }
    });
}
#[unsafe(export_name = "_embassy_trace_executor_idle")]
fn idle(_: u32) {
    cortex_m::interrupt::free(|_| {
        let depth = EXECUTOR_DEPTH.load(Ordering::Relaxed);
        EXECUTOR_DEPTH.store(depth - 1, Ordering::Relaxed);
        if depth != 1 {
            return;
        }
        IDLE_START.store(Instant::now().as_ticks() as u32, Ordering::Relaxed);
        IDLE_OPEN.store(true, Ordering::Release);
    });
}
#[unsafe(export_name = "_embassy_trace_task_new")]
fn task_new(_: u32, _: u32) {}
#[unsafe(export_name = "_embassy_trace_task_end")]
fn task_end(_: u32, _: u32) {}
#[unsafe(export_name = "_embassy_trace_task_exec_begin")]
fn exec_begin(executor: u32, _: u32) {
    if executor != THREAD_EXECUTOR.load(Ordering::Relaxed) {
        return;
    }
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    POLL_START.store(Instant::now().as_ticks() as u32, Ordering::Relaxed);
}
#[unsafe(export_name = "_embassy_trace_task_exec_end")]
fn exec_end(executor: u32, task: u32) {
    if executor != THREAD_EXECUTOR.load(Ordering::Relaxed) {
        return;
    }
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let elapsed =
        (Instant::now().as_ticks() as u32).wrapping_sub(POLL_START.load(Ordering::Relaxed));
    if MAX_POLL_US.fetch_max(elapsed, Ordering::Relaxed) < elapsed {
        MAX_POLL_TASK.store(task, Ordering::Relaxed);
    }
}
pub fn reset_poll_peak() {
    MAX_POLL_US.store(0, Ordering::Relaxed);
    MAX_POLL_TASK.store(0, Ordering::Relaxed);
}
#[unsafe(export_name = "_embassy_trace_task_ready_begin")]
fn ready_begin(_: u32, _: u32) {}

pub struct Sample {
    pub permille: u64,
    pub active_ms: u32,
    pub idle_ms: u32,
    pub window_ms: u32,
}
impl core::fmt::Display for Sample {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "usage={}.{}% active_ms={} idle_ms={} window_ms={} cadence_s=60 basis=executors",
            self.permille / 10,
            self.permille % 10,
            self.active_ms,
            self.idle_ms,
            self.window_ms
        )
    }
}
pub fn reset() -> u32 {
    IDLE_TICKS.store(0, Ordering::Relaxed);
    Instant::now().as_ticks() as u32
}
pub fn sample(previous: &mut u32) -> Sample {
    let now = Instant::now().as_ticks() as u32;
    let elapsed = now.wrapping_sub(*previous);
    *previous = now;
    let idle = IDLE_TICKS.swap(0, Ordering::AcqRel).min(elapsed);
    let active = elapsed - idle;
    Sample {
        permille: u64::from(active) * 1000 / u64::from(elapsed.max(1)),
        active_ms: active / 1000,
        idle_ms: idle / 1000,
        window_ms: elapsed / 1000,
    }
}
