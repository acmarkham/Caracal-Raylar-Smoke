use super::*;
use raylar_rpc_service::{Call, Command, FaultSeverity, Registry, Type, Value};
use raylar_time_service::UtcTimestamp;
use std::{vec, vec::Vec};

#[derive(Default)]
struct Target {
    calls: Vec<u8>,
}
const REGISTRY: Registry<'_, Target> = Registry::new(&[&[
    Command::<Target>::new(
        "test.mark",
        "test",
        &[Type::U8],
        Type::Unit,
        |target, args| {
            let Value::U8(value) = args[0] else {
                unreachable!()
            };
            target.calls.push(value);
            Ok(Value::Unit)
        },
    ),
    Command::<Target>::new("test.soft", "test", &[], Type::Unit, |target, _| {
        target.calls.push(90);
        Err(raylar_rpc_service::Error::HandlerFailed {
            service: "test",
            code: 1,
        })
    })
    .with_fault_classifier(|_| FaultSeverity::Soft),
    Command::<Target>::new("test.hard", "test", &[], Type::Unit, |target, _| {
        target.calls.push(91);
        Err(raylar_rpc_service::Error::HandlerFailed {
            service: "test",
            code: 2,
        })
    }),
]]);
fn utc(seconds: i64) -> UtcTimestamp {
    UtcTimestamp::new(seconds, 0).unwrap()
}
fn mark(value: u8) -> Call {
    REGISTRY.parse(&std::format!("test.mark({value})")).unwrap()
}
fn schedule() -> Schedule {
    let mut schedule = Schedule::new(12, true, Repeat::Hourly, 4);
    schedule.set_slots(&[0, 1, 1, 0]).unwrap();
    schedule.define_state(0, &[mark(0)], &[mark(10)]).unwrap();
    schedule.define_state(1, &[mark(1)], &[mark(11)]).unwrap();
    schedule
}

#[test]
fn calendar_alignment_includes_leap_years_variable_months_and_monday_weeks() {
    let week = position(Repeat::Weekly, 7, utc(0)).unwrap();
    assert_eq!(week.period_start, utc(-259_200));
    assert_eq!(week.slot, 3);
    let february = position(Repeat::Monthly, 4, utc(1_706_745_600)).unwrap();
    assert_eq!(february.period_start, utc(1_706_745_600));
    assert_eq!(february.period_end, utc(1_709_251_200));
    assert_eq!(february.next_boundary, utc(1_707_372_000));
    let leap_year = position(Repeat::Yearly, 12, utc(1_704_067_200)).unwrap();
    assert_eq!(leap_year.period_end, utc(1_735_689_600));
    assert_eq!(leap_year.next_boundary, utc(1_706_702_400));
    let ordinary_year = position(Repeat::Yearly, 12, utc(1_672_531_200)).unwrap();
    assert_eq!(ordinary_year.period_end, utc(1_704_067_200));
    for repeat in [
        Repeat::Hourly,
        Repeat::Daily,
        Repeat::Weekly,
        Repeat::Monthly,
        Repeat::Yearly,
    ] {
        let position = position(repeat, 1, utc(1_704_067_200)).unwrap();
        assert_eq!(position.slot, 0);
        assert_eq!(position.next_boundary, position.period_end);
    }
}

#[test]
fn non_dividing_slot_boundaries_round_up_without_drift() {
    for count in 1..=MAX_SLOTS as u16 {
        let mut current = position(Repeat::Hourly, count, utc(0)).unwrap();
        for expected in 1..count {
            let boundary = current.next_boundary;
            let previous = UtcTimestamp::from_micros(boundary.as_micros() - 1);
            assert_eq!(
                position(Repeat::Hourly, count, previous).unwrap().slot,
                expected - 1
            );
            current = position(Repeat::Hourly, count, boundary).unwrap();
            assert_eq!(current.slot, expected);
        }
        assert_eq!(current.next_boundary, utc(3600));
        assert_eq!(position(Repeat::Hourly, count, utc(3600)).unwrap().slot, 0);
    }
    assert_eq!(position(Repeat::Daily, 0, utc(0)), Err(Error::InvalidSlots));
    assert_eq!(
        position(Repeat::Daily, 257, utc(0)),
        Err(Error::InvalidSlots)
    );
    assert_eq!(
        position(
            Repeat::Daily,
            4,
            UtcTimestamp {
                seconds: 0,
                microseconds: 1_000_000
            }
        ),
        Err(Error::InvalidTime)
    );
}

#[test]
fn gps_gate_initial_entry_same_state_wrap_and_time_jumps() {
    let schedule = schedule();
    let bytes = schedule.encode().unwrap();
    let schedule = ScheduleView::new(&bytes, &REGISTRY).unwrap();
    let mut events = Vec::new();
    let mut scheduler =
        Scheduler::new(Some(schedule), &REGISTRY, &mut |event| events.push(event)).unwrap();
    let mut target = Target::default();
    assert!(matches!(events[0], Event::Loaded { revision: 12, .. }));
    for (time, gps) in [(None, false), (Some(utc(2200)), false), (None, true)] {
        scheduler
            .poll(time, gps, &REGISTRY, &mut target, &mut |_| {})
            .unwrap();
    }
    assert!(target.calls.is_empty());
    scheduler
        .poll(Some(utc(2200)), true, &REGISTRY, &mut target, &mut |_| {})
        .unwrap();
    assert_eq!(target.calls, [1]); // Initial slot two; earlier slots skipped.
    scheduler
        .poll(Some(utc(1000)), false, &REGISTRY, &mut target, &mut |_| {})
        .unwrap();
    assert_eq!(target.calls, [1]); // Backward correction to the same state.
    scheduler
        .poll(Some(utc(2700)), false, &REGISTRY, &mut target, &mut |_| {})
        .unwrap();
    assert_eq!(target.calls, [1, 11, 0]);
    scheduler
        .poll(Some(utc(3600)), false, &REGISTRY, &mut target, &mut |_| {})
        .unwrap();
    assert_eq!(target.calls, [1, 11, 0]); // Same state across period boundary.
    scheduler
        .poll(
            Some(utc(3600 * 100 + 2000)),
            false,
            &REGISTRY,
            &mut target,
            &mut |_| {},
        )
        .unwrap();
    assert_eq!(target.calls, [1, 11, 0, 10, 1]); // Direct selection after missed cycles.
}

#[test]
fn loss_of_valid_time_suspends_and_resume_does_not_reenter_the_same_state() {
    let schedule = schedule();
    let bytes = schedule.encode().unwrap();
    let schedule = ScheduleView::new(&bytes, &REGISTRY).unwrap();
    let mut scheduler = Scheduler::new(Some(schedule), &REGISTRY, &mut |_| {}).unwrap();
    let mut target = Target::default();
    scheduler
        .poll(Some(utc(0)), true, &REGISTRY, &mut target, &mut |_| {})
        .unwrap();
    scheduler
        .poll(None, false, &REGISTRY, &mut target, &mut |_| {})
        .unwrap();
    assert_eq!(scheduler.status().run, RunStatus::Suspended);
    assert!(!scheduler.status().utc_valid);
    scheduler
        .poll(Some(utc(100)), false, &REGISTRY, &mut target, &mut |_| {})
        .unwrap();
    assert_eq!(target.calls, [0]);
    assert_eq!(scheduler.status().run, RunStatus::Running);
}

#[test]
fn rpc_policy_controls_soft_continuation_and_hard_fault_latching() {
    for phase in [Phase::Entry, Phase::Exit] {
        for hard in [false, true] {
            let fault = REGISTRY
                .parse(if hard { "test.hard()" } else { "test.soft()" })
                .unwrap();
            let mut schedule = Schedule::new(1, true, Repeat::Hourly, 2);
            schedule.set_slots(&[0, 1]).unwrap();
            schedule
                .define_state(
                    0,
                    &[],
                    if phase == Phase::Exit {
                        core::slice::from_ref(&fault)
                    } else {
                        &[]
                    },
                )
                .unwrap();
            let entry = if phase == Phase::Entry {
                vec![fault, mark(2)]
            } else {
                vec![mark(2)]
            };
            schedule.define_state(1, &entry, &[]).unwrap();
            let bytes = schedule.encode().unwrap();
            let schedule = ScheduleView::new(&bytes, &REGISTRY).unwrap();
            let mut scheduler = Scheduler::new(Some(schedule), &REGISTRY, &mut |_| {}).unwrap();
            let mut target = Target::default();
            scheduler
                .poll(Some(utc(0)), true, &REGISTRY, &mut target, &mut |_| {})
                .unwrap();
            let mut events = Vec::new();
            scheduler
                .poll(
                    Some(utc(1800)),
                    false,
                    &REGISTRY,
                    &mut target,
                    &mut |event| events.push(event),
                )
                .unwrap();
            if hard {
                assert_eq!(target.calls, [91]);
                assert_eq!(scheduler.status().run, RunStatus::Faulted);
                scheduler
                    .poll(Some(utc(0)), true, &REGISTRY, &mut target, &mut |_| {})
                    .unwrap();
                assert_eq!(target.calls, [91]);
            } else {
                assert_eq!(target.calls, [90, 2]);
                assert_eq!(scheduler.status().run, RunStatus::Running);
            }
            assert!(events.iter().any(|event| matches!(event, Event::Transition { result, .. }
                if *result == if hard { TransitionResult::HardFault } else { TransitionResult::SoftFaults })));
        }
    }
}

#[test]
fn persistence_is_canonical_packed_self_contained_and_checksum_protected() {
    let first = schedule();
    let mut reordered = Schedule::new(12, true, Repeat::Hourly, 4);
    reordered.set_slots(&[0, 1, 1, 0]).unwrap();
    reordered.define_state(1, &[mark(1)], &[mark(11)]).unwrap();
    reordered.define_state(0, &[mark(0)], &[mark(10)]).unwrap();
    assert_eq!(first.checksum(), reordered.checksum());
    let encoded = first.encode().unwrap();
    assert_eq!(&encoded[10..12], &[0x01, 0x10]);
    assert_eq!(Schedule::decode(&encoded, &REGISTRY).unwrap(), first);
    for index in 0..encoded.len() {
        let mut damaged = encoded.clone();
        damaged[index] ^= 1;
        assert!(Schedule::decode(&damaged, &REGISTRY).is_err());
    }
    for length in 0..encoded.len() {
        assert!(Schedule::decode(&encoded[..length], &REGISTRY).is_err());
    }
    let mut odd = Schedule::new(0, true, Repeat::Daily, 3);
    odd.set_slots(&[0, 15, 0]).unwrap();
    odd.define_state(0, &[], &[]).unwrap();
    odd.define_state(15, &[], &[]).unwrap();
    assert_eq!(&odd.encode().unwrap()[10..12], &[0x0F, 0]);
    assert!(odd.validate(&REGISTRY).is_ok());
}

#[test]
fn limits_missing_states_noop_disabled_and_overrun() {
    let mut schedule = Schedule::new(0, true, Repeat::Daily, 1);
    schedule.set_slots(&[15]).unwrap();
    assert_eq!(schedule.validate(&REGISTRY), Err(Error::MissingState));
    assert_eq!(
        schedule.define_state(16, &[], &[]),
        Err(Error::InvalidState)
    );
    assert_eq!(
        schedule.define_state(15, &[mark(0); MAX_CHAIN_COMMANDS + 1], &[]),
        Err(Error::Capacity)
    );
    schedule.define_state(15, &[], &[]).unwrap();
    assert_eq!(
        schedule.define_state(15, &[], &[]),
        Err(Error::DuplicateState)
    );
    let bytes = schedule.encode().unwrap();
    let schedule = ScheduleView::new(&bytes, &REGISTRY).unwrap();
    let mut scheduler = Scheduler::new(Some(schedule), &REGISTRY, &mut |_| {}).unwrap();
    let mut target = Target::default();
    scheduler
        .poll(Some(utc(0)), true, &REGISTRY, &mut target, &mut |_| {})
        .unwrap();
    let mut events = Vec::new();
    scheduler.check_overrun(utc(86_400), &mut |event| events.push(event));
    assert!(matches!(events.as_slice(), [Event::Overrun { .. }]));
    assert!(target.calls.is_empty());
    let mut disabled = Scheduler::new(None, &REGISTRY, &mut |_| {}).unwrap();
    disabled
        .poll(Some(utc(0)), true, &REGISTRY, &mut target, &mut |_| {})
        .unwrap();
    assert_eq!(disabled.status().run, RunStatus::Disabled);
}

#[test]
fn full_slot_and_state_tables_fit_and_command_arena_failure_is_atomic() {
    let mut full = Schedule::new(0, true, Repeat::Yearly, MAX_SLOTS as u16);
    let slots: Vec<u8> = (0..MAX_SLOTS)
        .map(|index| (index % MAX_STATES) as u8)
        .collect();
    full.set_slots(&slots).unwrap();
    for id in 0..MAX_STATES as u8 {
        full.define_state(id, &[], &[]).unwrap();
    }
    full.validate(&REGISTRY).unwrap();
    assert_eq!(
        Schedule::decode(&full.encode().unwrap(), &REGISTRY).unwrap(),
        full
    );

    let mut bounded = Schedule::new(0, true, Repeat::Hourly, 1);
    bounded.set_slots(&[0]).unwrap();
    bounded
        .define_state(0, &[mark(0); 8], &[mark(1); 8])
        .unwrap();
    let encoded = bounded.encode().unwrap();
    assert_eq!(
        bounded.define_state(1, &[mark(2); 8], &[]),
        Err(Error::Capacity)
    );
    assert!(!bounded.has_state(1));
    assert_eq!(bounded.encode().unwrap(), encoded);
}

#[test]
fn immutable_view_borrows_canonical_storage_without_copying_tables() {
    let original = schedule();
    let bytes = original.encode().unwrap();
    let view = ScheduleView::new(&bytes, &REGISTRY).unwrap();
    assert_eq!(view.as_bytes().as_ptr(), bytes.as_ptr());
    assert_eq!(core::mem::size_of_val(&view), core::mem::size_of::<&[u8]>());
    assert_eq!(view.revision(), original.revision);
    assert_eq!(view.checksum(), original.checksum().unwrap());
    for slot in 0..original.slots_per_period {
        assert_eq!(view.state_at(slot), original.state_at(slot));
    }
    for id in 0..2 {
        for phase in [Phase::Entry, Phase::Exit] {
            let mapped: Vec<_> = view.calls(id, phase, &REGISTRY).unwrap().collect();
            let built: Vec<_> = original.calls(id, phase, &REGISTRY).unwrap().collect();
            assert_eq!(mapped, built);
        }
    }
    for length in 0..bytes.len() {
        assert!(ScheduleView::new(&bytes[..length], &REGISTRY).is_err());
    }
    for index in 0..bytes.len() {
        let mut corrupt = bytes.clone();
        corrupt[index] ^= 1;
        assert!(ScheduleView::new(&corrupt, &REGISTRY).is_err());
    }
}

#[test]
fn immutable_view_checks_bounds_after_a_valid_checksum_and_rejects_unknown_commands() {
    let bytes = schedule().encode().unwrap();
    for (offset, value) in [
        (0, 2),
        (6, 2),
        (7, 9),
        (8, 0),
        (9, 2),
        (12, 17),
        (13, 16),
        (14, 9),
    ] {
        let mut corrupt = bytes.clone();
        corrupt[offset] = value;
        let end = corrupt.len() - 4;
        let crc = crate::model::crc32(&corrupt[..end]);
        corrupt[end..].copy_from_slice(&crc.to_le_bytes());
        assert!(
            ScheduleView::new(&corrupt, &REGISTRY).is_err(),
            "offset {offset}"
        );
    }
    let empty: Registry<'_, Target> = Registry::new(&[]);
    assert!(matches!(
        ScheduleView::new(&bytes, &empty),
        Err(Error::Rpc(raylar_rpc_service::Error::UnknownCommand))
    ));
}
