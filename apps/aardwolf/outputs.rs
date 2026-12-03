//! RPC requests are consumed by the board's existing UI owners. LED overrides
//! persist until released; beeps use a bounded single pending request.
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use raylar_rpc_service::{Command, Error, Type, Value};

static LEDS: AtomicU32 = AtomicU32::new(0);
static BEEP: AtomicU32 = AtomicU32::new(0);
pub const LED_COUNT: u8 = if cfg!(feature = "profile-l4") { 3 } else { 5 };

pub struct Commands<C>(core::marker::PhantomData<fn(&mut C)>);
impl<C> Commands<C> {
    pub const COMMANDS: [Command<C>; 3] = [
        Command::new(
            "beeper.beep",
            "beeper",
            &[Type::U32, Type::U32],
            Type::Unit,
            |_, args| {
                let [Value::U32(hz), Value::U32(ms)] = args else {
                    unreachable!()
                };
                if !(100..=10_000).contains(hz) {
                    return Err(Error::InvalidArgumentValue { index: 0 });
                }
                if !(1..=5_000).contains(ms) {
                    return Err(Error::InvalidArgumentValue { index: 1 });
                }
                BEEP.compare_exchange(0, (*hz << 16) | *ms, Relaxed, Relaxed)
                    .map_err(|_| Error::ServiceUnavailable { service: "beeper" })?;
                Ok(Value::Unit)
            },
        ),
        Command::new(
            "led.set",
            "led",
            &[Type::U8, Type::Bool],
            Type::Unit,
            |_, args| {
                let [Value::U8(id), Value::Bool(on)] = args else {
                    unreachable!()
                };
                assign(*id, if *on { 2 } else { 1 })?;
                Ok(Value::Unit)
            },
        ),
        Command::new("led.release", "led", &[Type::U8], Type::Unit, |_, args| {
            let [Value::U8(id)] = args else {
                unreachable!()
            };
            assign(*id, 0)?;
            Ok(Value::Unit)
        }),
    ];
}
fn assign(id: u8, value: u32) -> raylar_rpc_service::Result<()> {
    if id >= LED_COUNT {
        return Err(Error::UnsupportedValue { index: 0 });
    }
    let shift = u32::from(id) * 2;
    let _ = LEDS.fetch_update(Relaxed, Relaxed, |old| {
        Some((old & !(3 << shift)) | (value << shift))
    });
    Ok(())
}
pub fn led(id: u8) -> Option<bool> {
    if id >= LED_COUNT {
        return None;
    }
    match (LEDS.load(Relaxed) >> (u32::from(id) * 2)) & 3 {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}
pub fn take_beep() -> Option<(u32, u32)> {
    let request = BEEP.swap(0, Relaxed);
    (request != 0).then_some((request >> 16, request & 0xffff))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn output_requests_are_bounded_and_leds_can_return_to_automatic_policy() {
        let commands = Commands::<()>::COMMANDS;
        let beep = &commands[0];
        assert!(beep
            .invoke(&[Value::U32(99), Value::U32(150)], &mut ())
            .is_err());
        assert!(beep
            .invoke(&[Value::U32(700), Value::U32(5001)], &mut ())
            .is_err());
        beep.invoke(&[Value::U32(700), Value::U32(150)], &mut ())
            .unwrap();
        assert!(matches!(
            beep.invoke(&[Value::U32(1000), Value::U32(100)], &mut ()),
            Err(Error::ServiceUnavailable { .. })
        ));
        assert_eq!(take_beep(), Some((700, 150)));
        assert_eq!(take_beep(), None);
        for id in 0..LED_COUNT {
            commands[1]
                .invoke(&[Value::U8(id), Value::Bool(true)], &mut ())
                .unwrap();
            assert_eq!(led(id), Some(true));
            commands[1]
                .invoke(&[Value::U8(id), Value::Bool(false)], &mut ())
                .unwrap();
            assert_eq!(led(id), Some(false));
            commands[2].invoke(&[Value::U8(id)], &mut ()).unwrap();
            assert_eq!(led(id), None);
        }
        assert!(commands[1]
            .invoke(&[Value::U8(LED_COUNT), Value::Bool(true)], &mut ())
            .is_err());
    }
    #[cfg(feature = "scheduler-test-clock")]
    #[test]
    fn audible_visual_schedule_fits_firmware_limits() {
        test_schedule().validate(&crate::rpc::registry()).unwrap();
        assert_eq!(
            test_schedule().encode().unwrap().as_slice(),
            test_schedule_view().as_bytes()
        );
    }
    #[cfg(feature = "scheduler-sd-test")]
    #[test]
    fn real_sd_fixture_matches_its_canonical_flash_object_without_invocation() {
        let config = crate::configuration::manager()
            .resolve(
                include_bytes!("../../docs/scheduler/sd-config.caracal"),
                &crate::rpc::registry(),
                &crate::configuration::Capabilities::U5,
            )
            .unwrap();
        let schedule = config.schedule().unwrap();
        assert_eq!(schedule.revision, 2026120201);
        assert_eq!(schedule.slots_per_period, 240);
        assert_eq!(
            schedule.encode().unwrap().as_slice(),
            include_bytes!("../../docs/scheduler/sd-schedule-v1.bin")
        );
        assert!(
            !crate::configuration::Settings::from_snapshot(&config)
                .unwrap()
                .audio
                .enabled
        );
    }
}

#[cfg(feature = "scheduler-test-clock")]
pub fn test_schedule_view() -> raylar_scheduler_service::ScheduleView<'static> {
    // include_bytes! places the immutable object in the firmware's .rodata.
    static BYTES: &[u8] = include_bytes!("fixtures/output-schedule-v1.bin");
    raylar_scheduler_service::ScheduleView::new(BYTES, &crate::rpc::registry())
        .expect("compiled fixture")
}

/// Host-side builder checks that the compiled flash object has the intended semantics.
#[cfg(all(feature = "scheduler-test-clock", test))]
pub fn test_schedule() -> raylar_scheduler_service::Schedule {
    use raylar_scheduler_service::{Repeat, Schedule};
    let registry = crate::rpc::registry();
    let mut schedule = Schedule::new(20261202, true, Repeat::Hourly, 256);
    let mut slots = [0; 256];
    for (index, slot) in slots.iter_mut().enumerate() {
        *slot = (index % 3) as u8;
    }
    schedule.set_slots(&slots).unwrap();
    for id in 0..3 {
        let (on, off, beep) = match id {
            0 => (
                "led.set(0,true)",
                "led.set(0,false)",
                "beeper.beep(700,150)",
            ),
            1 => (
                "led.set(1,true)",
                "led.set(1,false)",
                "beeper.beep(1000,150)",
            ),
            _ => (
                "led.set(2,true)",
                "led.set(2,false)",
                "beeper.beep(1400,150)",
            ),
        };
        schedule
            .define_state(
                id,
                &[registry.parse(on).unwrap(), registry.parse(beep).unwrap()],
                &[registry.parse(off).unwrap()],
            )
            .unwrap();
    }
    schedule
}
