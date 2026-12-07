//! Application adapters for the independent scheduler service.
use embassy_time::{Duration, Instant, Timer};
use raylar_logging_service::{LogLevel, LoggerHandle};
use raylar_scheduler_service::Event;
use raylar_time_service::{TimeSource, TimeState, UtcTimestamp};

/// Time Service considers synchronized and degraded mappings usable. Invalid
/// mappings suspend scheduling; laboratory seeds never satisfy the GPS gate.
pub fn clock(state: &TimeState, now: Instant) -> (Option<UtcTimestamp>, bool) {
    let gps = matches!(
        state.active_time_source,
        TimeSource::GpsNmea | TimeSource::GpsPps
    ) || matches!(
        state.first_anchor_source,
        TimeSource::GpsNmea | TimeSource::GpsPps
    );
    (
        state.system_to_utc(now).ok(),
        gps || ((cfg!(feature = "scheduler-test-clock") || cfg!(feature = "scheduler-sd-test"))
            && state.active_time_source == TimeSource::Laboratory),
    )
}

pub fn log<const M: usize, const Q: usize>(logger: LoggerHandle<'_, M, Q>, event: Event) {
    #[cfg(feature = "firmware")]
    defmt::info!("SCHEDULER event={:?}", defmt::Debug2Format(&event));
    let level = match event {
        Event::RpcFault { fault, .. }
            if fault.severity == raylar_rpc_service::FaultSeverity::Hard =>
        {
            LogLevel::Error
        }
        Event::Stopped(_) => LogLevel::Error,
        Event::RpcFault { .. } | Event::Overrun { .. } | Event::Suspended => LogLevel::Warn,
        _ => LogLevel::Info,
    };
    // Transition and fault events carry an explicit UTC timestamp even if the
    // logging sink later flushes the message under a corrected clock mapping.
    match event {
        Event::Loaded {
            format_version,
            revision,
            checksum_crc32,
            enabled,
            repeat,
            slots,
            states,
        } => {
            let _ = logger.log(level, format_args!("format_version={} revision={} checksum_crc32=0x{:08X} enabled={} repeat={:?} slots={} states={}",
                format_version, revision, checksum_crc32, enabled, repeat, slots, states));
        }
        Event::Transition {
            utc,
            slot,
            previous,
            next,
            result,
        } => {
            let _ = logger.log(
                level,
                format_args!(
                    "utc_unix={}.{:06} slot={} state={:?}->0x{:X} result={:?}",
                    utc.seconds, utc.microseconds, slot, previous, next, result
                ),
            );
        }
        Event::RpcFault {
            utc,
            slot,
            previous,
            next,
            state,
            phase,
            command,
            fault,
        } => {
            let _ = logger.log(level, format_args!("utc_unix={}.{:06} slot={} transition={:?}->{} state={} phase={:?} command={} severity={:?} error={:?}",
                utc.seconds, utc.microseconds, slot, previous, next, state, phase, command, fault.severity, fault.error));
        }
        _ => {
            let _ = logger.log(level, format_args!("{:?}", event));
        }
    }
}

/// Each iteration lends live controls for one synchronous RPC chain. No mutable
/// service borrow survives the timer wait or a later registry instantiation.
pub async fn run<const M: usize, const Q: usize>(
    schedule: Option<raylar_scheduler_service::ScheduleView<'_>>,
    mut audio: impl raylar_audio_service::AudioControl,
    mut recording: impl raylar_audio_recorder_service::rpc::RecordingControl,
    read_time: impl Fn() -> TimeState,
    logger: LoggerHandle<'_, M, Q>,
) {
    use raylar_scheduler_service::{RunStatus, Scheduler};
    #[cfg(feature = "firmware")]
    if let Some(schedule) = schedule {
        let start = schedule.as_bytes().as_ptr() as usize;
        let length = schedule.as_bytes().len();
        let capacity = if cfg!(feature = "board-l4") {
            1024 * 1024
        } else {
            4 * 1024 * 1024
        };
        let in_flash = [0x0800_0000usize, 0x0C00_0000].into_iter().any(|base| {
            start >= base
                && start
                    .checked_add(length)
                    .is_some_and(|end| end <= base + capacity)
        });
        assert!(in_flash, "runtime schedule must reside in flash");
        defmt::info!(
            "SCHEDULER flash object address=0x{:08x} bytes={} revision={}",
            start,
            length,
            schedule.revision()
        );
    }
    let mut observer = |event| log(logger, event);
    let mut scheduler = match Scheduler::new(schedule, &crate::rpc::registry(), &mut observer) {
        Ok(scheduler) => scheduler,
        Err(error) => {
            observer(Event::Stopped(error));
            return;
        }
    };
    if scheduler.status().run == RunStatus::Disabled {
        return;
    }
    loop {
        // Resume uses a clean reset and reloads /config.caracal. Never execute
        // entry/exit RPCs against owners that are closing their streams.
        if crate::safe_removal::REMOVAL.requested() {
            core::future::pending::<()>().await;
        }
        let Some(deadline) = step(
            &mut scheduler,
            &mut audio,
            &mut recording,
            &read_time,
            &mut observer,
        ) else {
            return;
        };
        Timer::at(deadline).await;
    }
}

// Keep TimeState snapshots and RPC call temporaries on the synchronous stack,
// outside the task's permanent async storage on small-RAM targets.
fn step(
    scheduler: &mut raylar_scheduler_service::Scheduler<'_>,
    audio: &mut impl raylar_audio_service::AudioControl,
    recording: &mut impl raylar_audio_recorder_service::rpc::RecordingControl,
    read_time: &impl Fn() -> TimeState,
    observer: &mut impl FnMut(Event),
) -> Option<Instant> {
    let (utc, gps) = clock(&read_time(), Instant::now());
    let registry = crate::rpc::registry();
    let mut context = crate::rpc::Context {
        audio: Some(audio),
        recording: Some(recording),
    };
    let _ = scheduler.poll(utc, gps, &registry, &mut context, observer);
    if let (Some(before), Some(after)) = (utc, clock(&read_time(), Instant::now()).0) {
        if after >= before {
            scheduler.check_overrun(after, observer);
        }
    }
    if scheduler.status().run == raylar_scheduler_service::RunStatus::Faulted {
        return None;
    }
    // Absolute boundaries avoid drift. Recheck clock corrections and validity
    // at least once per second, including GPS holdover changes.
    let now = Instant::now();
    let boundary = scheduler
        .status()
        .position
        .and_then(|position| read_time().utc_to_system(position.next_boundary).ok())
        // Time Service's inverse mapping rounds down; wake one tick later so
        // fractional frequency corrections cannot wake just before a boundary.
        .map(|deadline| deadline + Duration::from_ticks(1));
    Some(
        boundary
            .filter(|boundary| *boundary > now)
            .map_or(now + Duration::from_millis(100), |boundary| {
                boundary.min(now + Duration::from_secs(1))
            }),
    )
}
