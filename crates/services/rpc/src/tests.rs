use super::*;

#[derive(Default)]
struct Context {
    calls: usize,
    value: u32,
}

fn set(context: &mut Context, value: u32, enabled: bool) -> Result<()> {
    context.calls += 1;
    context.value = if enabled { value } else { 0 };
    Ok(())
}

fn get(context: &mut Context) -> Result<u32> {
    Ok(context.value)
}

const REGISTRY: Registry<'_, Context> = Registry::new(&[
    &[rpc_command!("test.set", "test", Context, set, (value: u32, enabled: bool) -> ())],
    &[rpc_command!("test.get", "test", Context, get, () -> u32)],
]);

#[test]
fn restricted_expressions_validate_without_invocation_and_preserve_exact_types() {
    let call = REGISTRY.parse(" test.set( 4294967295, true ) ").unwrap();
    assert_eq!(call.name, "test.set");
    assert_eq!(call.arguments(), &[Value::U32(u32::MAX), Value::Bool(true)]);
    assert!(REGISTRY.parse("test.get()").unwrap().arguments().is_empty());
    for expression in [
        "test.set(4294967296,true)",
        "test.set(-1,true)",
        "test.set(1,1)",
        "test.set(true,1)",
        "test.set(1)",
        "test.set(1,true,2)",
        "test.set(1+2,true)",
        "test.set(test.get(),true)",
        "test.get();test.get()",
        "test.get() trailing",
        "test.get(",
        "test.get(,)",
        "missing()",
    ] {
        assert!(REGISTRY.parse(expression).is_err(), "accepted {expression}");
    }
    let mut context = Context::default();
    assert_eq!(context.calls, 0);
    REGISTRY
        .invoke(call.name, call.arguments(), &mut context)
        .unwrap();
    assert_eq!(context.calls, 1);
}

#[test]
fn classified_invocations_preserve_errors_and_service_owned_severity() {
    const SOFT: Command<()> = Command::new("test.soft", "test", &[], Type::Unit, |_, _| {
        Err(Error::HandlerFailed {
            service: "test",
            code: 42,
        })
    })
    .with_fault_classifier(|_| FaultSeverity::Soft);
    assert_eq!(
        SOFT.invoke_classified(&[], &mut ()),
        Err(InvocationError {
            error: Error::HandlerFailed {
                service: "test",
                code: 42
            },
            severity: FaultSeverity::Soft,
        })
    );
    assert_eq!(
        Error::ServiceUnavailable { service: "test" }.severity(),
        FaultSeverity::Soft
    );
    assert_eq!(
        Error::UnsupportedValue { index: 0 }.severity(),
        FaultSeverity::Soft
    );
    assert_eq!(Error::UnknownCommand.severity(), FaultSeverity::Hard);
    assert_eq!(
        Error::HandlerFailed {
            service: "test",
            code: 42
        }
        .severity(),
        FaultSeverity::Hard
    );
    assert_eq!(
        REGISTRY
            .invoke_classified("missing", &[], &mut Context::default())
            .unwrap_err()
            .severity,
        FaultSeverity::Hard
    );
}

#[test]
fn static_registration_resolution_dispatch_and_typed_return() {
    assert_eq!(REGISTRY.commands().count(), 2);
    let command = REGISTRY.resolve("test.set").unwrap();
    assert_eq!(command.service, "test");
    assert_eq!(command.arguments, &[Type::U32, Type::Bool]);
    assert_eq!(REGISTRY.resolve("test.get").unwrap().returns, Type::U32);
    let mut context = Context::default();
    assert_eq!(
        REGISTRY.invoke(
            "test.set",
            &[Value::U32(16_000), Value::Bool(true)],
            &mut context
        ),
        Ok(Value::Unit)
    );
    assert_eq!(
        REGISTRY.invoke("test.get", &[], &mut context),
        Ok(Value::U32(16_000))
    );
    assert_eq!(context.calls, 1);
}

#[test]
fn invalid_calls_never_enter_handler() {
    let mut context = Context::default();
    for name in ["", "TEST.SET", "test", "test.set.extra", "test.set "] {
        assert_eq!(
            REGISTRY.invoke(name, &[], &mut context),
            Err(Error::UnknownCommand)
        );
    }
    for arguments in [
        &[][..],
        &[Value::U32(1)][..],
        &[Value::U32(1), Value::Bool(true), Value::Unit][..],
    ] {
        assert_eq!(
            REGISTRY.invoke("test.set", arguments, &mut context),
            Err(Error::InvalidArgumentCount {
                expected: 2,
                actual: arguments.len()
            })
        );
    }
    assert_eq!(
        REGISTRY.invoke("test.set", &[Value::U8(1), Value::Bool(true)], &mut context),
        Err(Error::InvalidArgumentType {
            index: 0,
            expected: Type::U32,
            actual: Type::U8
        })
    );
    assert_eq!(
        REGISTRY.invoke("test.set", &[Value::U32(1), Value::U8(1)], &mut context),
        Err(Error::InvalidArgumentType {
            index: 1,
            expected: Type::Bool,
            actual: Type::U8
        })
    );
    assert_eq!(context.calls, 0);
}

#[test]
fn empty_registry_and_handler_errors() {
    const EMPTY: Registry<'_, ()> = Registry::new(&[]);
    assert_eq!(EMPTY.commands().count(), 0);
    assert_eq!(
        EMPTY.invoke("none", &[], &mut ()),
        Err(Error::UnknownCommand)
    );
    for error in [
        Error::InvalidArgumentValue { index: 0 },
        Error::UnsupportedValue { index: 0 },
        Error::ServiceUnavailable { service: "test" },
        Error::HandlerFailed {
            service: "test",
            code: 123,
        },
    ] {
        fn fail(context: &mut Error, _: &[Value]) -> Result {
            Err(*context)
        }
        let command = Command::new("test.fail", "test", &[], Type::Unit, fail);
        let mut context = error;
        assert_eq!(command.invoke(&[], &mut context), Err(error));
    }
}

#[test]
fn invalid_return_is_detected() {
    let command = Command::new("test.bad", "test", &[], Type::Bool, |_: &mut (), _| {
        Ok(Value::U32(1))
    });
    assert_eq!(
        command.invoke(&[], &mut ()),
        Err(Error::InvalidReturnType {
            expected: Type::Bool,
            actual: Type::U32
        })
    );
}

#[test]
fn duplicate_names_in_one_or_different_services_are_rejected() {
    fn command(service: &'static str) -> Command<()> {
        Command::new("test.same", service, &[], Type::Unit, |_, _| {
            Ok(Value::Unit)
        })
    }
    assert!(std::panic::catch_unwind(|| {
        let entries = [command("first"), command("second")];
        let _ = Registry::new(&[&entries]);
    })
    .is_err());
    assert!(std::panic::catch_unwind(|| {
        let first = [command("first")];
        let second = [command("second")];
        let _ = Registry::new(&[&first, &second]);
    })
    .is_err());
}

#[test]
fn empty_names_are_rejected() {
    for (name, service) in [("", "test"), ("test.name", "")] {
        assert!(std::panic::catch_unwind(|| {
            let entries = [Command::new(
                name,
                service,
                &[],
                Type::Unit,
                |_: &mut (), _| Ok(Value::Unit),
            )];
            let _ = Registry::new(&[&entries]);
        })
        .is_err());
    }
}

#[test]
fn service_error_codes_and_scalar_types_round_trip() {
    assert_eq!(
        ControlError::Unavailable.at("owner", 2),
        Error::ServiceUnavailable { service: "owner" }
    );
    assert_eq!(
        ControlError::InvalidValue.at("owner", 2),
        Error::InvalidArgumentValue { index: 2 }
    );
    assert_eq!(
        ControlError::UnsupportedValue.at("owner", 2),
        Error::UnsupportedValue { index: 2 }
    );
    assert_eq!(
        ControlError::Failed(u32::MAX).at("owner", 2),
        Error::HandlerFailed {
            service: "owner",
            code: u32::MAX
        }
    );
    assert_eq!(u64::from_value(u64::MAX.into_value()), Some(u64::MAX));
    assert_eq!(i32::from_value(i32::MIN.into_value()), Some(i32::MIN));
    assert_eq!(u8::from_value(Value::U32(255)), None);
}
