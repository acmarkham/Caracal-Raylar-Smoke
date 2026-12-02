use crate::{position, Error, Phase, Position, Repeat, Result, ScheduleView};
use raylar_rpc_service::{FaultSeverity, InvocationError, Registry};
use raylar_time_service::UtcTimestamp;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStatus {
    Disabled,
    WaitingForUtc,
    Running,
    Suspended,
    Faulted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub run: RunStatus,
    pub utc_valid: bool,
    pub gps_acquired: bool,
    pub position: Option<Position>,
    pub state: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransitionResult {
    Complete,
    SoftFaults,
    HardFault,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Loaded {
        format_version: u16,
        revision: u32,
        checksum_crc32: u32,
        enabled: bool,
        repeat: Repeat,
        slots: u16,
        states: usize,
    },
    Disabled,
    WaitingForUtc,
    Suspended,
    Resumed,
    Transition {
        utc: UtcTimestamp,
        slot: u16,
        previous: Option<u8>,
        next: u8,
        result: TransitionResult,
    },
    RpcFault {
        utc: UtcTimestamp,
        slot: u16,
        previous: Option<u8>,
        next: u8,
        state: u8,
        phase: Phase,
        command: &'static str,
        fault: InvocationError,
    },
    Stopped(Error),
    Overrun {
        boundary: UtcTimestamp,
        completed: UtcTimestamp,
    },
}

/// A single sequential executor. No intermediate slots are queued or replayed.
/// Reinitializing this object clears a latched hard fault and enters the state
/// selected by the next valid GPS-derived clock reading.
pub struct Scheduler<'a> {
    schedule: Option<ScheduleView<'a>>,
    status: Status,
    transitioned: bool,
}

impl<'a> Scheduler<'a> {
    pub fn new<C: ?Sized>(
        schedule: Option<ScheduleView<'a>>,
        registry: &Registry<'_, C>,
        observer: &mut impl FnMut(Event),
    ) -> Result<Self> {
        if let Some(schedule) = schedule {
            // Revalidate the immutable backing bytes against this RPC registry.
            ScheduleView::new(schedule.as_bytes(), registry)?;
            observer(Event::Loaded {
                format_version: schedule.format_version(),
                revision: schedule.revision(),
                checksum_crc32: schedule.checksum(),
                enabled: schedule.enabled(),
                repeat: schedule.repeat(),
                slots: schedule.slots_per_period(),
                states: schedule.state_count(),
            });
        }
        let run = if schedule.is_some_and(|schedule| schedule.enabled()) {
            observer(Event::WaitingForUtc);
            RunStatus::WaitingForUtc
        } else {
            observer(Event::Disabled);
            RunStatus::Disabled
        };
        Ok(Self {
            schedule,
            status: Status {
                run,
                utc_valid: false,
                gps_acquired: false,
                position: None,
                state: None,
            },
            transitioned: false,
        })
    }

    pub fn status(&self) -> Status {
        self.status
    }

    /// `gps_derived` describes an admitted GPS clock anchor, never a laboratory
    /// or RTC seed. After the first such reading the Time Service decides whether
    /// holdover is valid by supplying Some(utc) or None. Unknown time suspends
    /// transitions and preserves the last entered state without executing exits.
    pub fn poll<C: ?Sized>(
        &mut self,
        utc: Option<UtcTimestamp>,
        gps_derived: bool,
        registry: &Registry<'_, C>,
        context: &mut C,
        observer: &mut impl FnMut(Event),
    ) -> Result<()> {
        self.transitioned = false;
        self.status.gps_acquired |= gps_derived && utc.is_some();
        self.status.utc_valid = utc.is_some() && self.status.gps_acquired;
        if matches!(self.status.run, RunStatus::Disabled | RunStatus::Faulted) {
            return Ok(());
        }
        let Some(now) = utc.filter(|_| self.status.gps_acquired) else {
            if self.status.run == RunStatus::Running {
                self.status.run = RunStatus::Suspended;
                observer(Event::Suspended);
            }
            return Ok(());
        };
        let schedule = self.schedule.ok_or(Error::Corrupt)?;
        let position = match position(schedule.repeat(), schedule.slots_per_period(), now) {
            Ok(position) => position,
            Err(error) => {
                self.status.run = RunStatus::Faulted;
                observer(Event::Stopped(error));
                return Err(error);
            }
        };
        let next = schedule.state_at(position.slot)?;
        let previous = self.status.state;
        self.status.position = Some(position);
        if self.status.run == RunStatus::Suspended {
            observer(Event::Resumed);
        }
        self.status.run = RunStatus::Running;
        if previous == Some(next) {
            return Ok(());
        }
        self.transitioned = true;
        let mut result = TransitionResult::Complete;
        for (state, phase) in previous
            .map(|id| (id, Phase::Exit))
            .into_iter()
            .chain(core::iter::once((next, Phase::Entry)))
        {
            for call in schedule.calls(state, phase, registry)? {
                let call = match call {
                    Ok(call) => call,
                    Err(error) => {
                        self.status.run = RunStatus::Faulted;
                        observer(Event::Stopped(error));
                        return Err(error);
                    }
                };
                if let Err(fault) = registry.invoke_classified(call.name, call.arguments(), context)
                {
                    observer(Event::RpcFault {
                        utc: now,
                        slot: position.slot,
                        previous,
                        next,
                        state,
                        phase,
                        command: call.name,
                        fault,
                    });
                    if fault.severity == FaultSeverity::Hard {
                        self.status.run = RunStatus::Faulted;
                        observer(Event::Transition {
                            utc: now,
                            slot: position.slot,
                            previous,
                            next,
                            result: TransitionResult::HardFault,
                        });
                        observer(Event::Stopped(Error::Rpc(fault.error)));
                        return Ok(());
                    }
                    result = TransitionResult::SoftFaults;
                }
            }
        }
        self.status.state = Some(next);
        observer(Event::Transition {
            utc: now,
            slot: position.slot,
            previous,
            next,
            result,
        });
        Ok(())
    }

    /// Sample the clock again after a synchronous chain. The next poll jumps
    /// directly to the current slot even when commands crossed several slots.
    pub fn check_overrun(&mut self, completed: UtcTimestamp, observer: &mut impl FnMut(Event)) {
        if self.transitioned {
            if let Some(position) = self.status.position {
                if completed >= position.next_boundary {
                    observer(Event::Overrun {
                        boundary: position.next_boundary,
                        completed,
                    });
                }
            }
        }
        self.transitioned = false;
    }
}
