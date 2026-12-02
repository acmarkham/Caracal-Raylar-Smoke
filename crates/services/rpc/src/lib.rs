#![no_std]

//! Synchronous, allocation-free RPC. Services own command tables and handlers;
//! the application composes tables and supplies a borrowed invocation context.
//! No startup task, runtime registration, global mutable state or transport is needed.

#[cfg(test)]
extern crate std;

mod expression;
pub use expression::{Call, MAX_ARGUMENTS};

/// Exact argument/return types. Integers are never implicitly narrowed/coerced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    Unit,
    Bool,
    U8,
    U32,
    I32,
    U64,
    /// Stable, service-owned enum type identifier.
    Enum(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value {
    Unit,
    Bool(bool),
    U8(u8),
    U32(u32),
    I32(i32),
    U64(u64),
    Enum { kind: &'static str, value: u32 },
}

impl Value {
    pub const fn kind(self) -> Type {
        match self {
            Self::Unit => Type::Unit,
            Self::Bool(_) => Type::Bool,
            Self::U8(_) => Type::U8,
            Self::U32(_) => Type::U32,
            Self::I32(_) => Type::I32,
            Self::U64(_) => Type::U64,
            Self::Enum { kind, .. } => Type::Enum(kind),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidExpression,
    UnknownCommand,
    InvalidArgumentCount {
        expected: usize,
        actual: usize,
    },
    InvalidArgumentType {
        index: usize,
        expected: Type,
        actual: Type,
    },
    InvalidArgumentValue {
        index: usize,
    },
    UnsupportedValue {
        index: usize,
    },
    ServiceUnavailable {
        service: &'static str,
    },
    /// The code is owned/documented by the named service and preserved verbatim.
    HandlerFailed {
        service: &'static str,
        code: u32,
    },
    InvalidReturnType {
        expected: Type,
        actual: Type,
    },
}

pub type Result<T = Value> = core::result::Result<T, Error>;

/// Common RPC policy, shared by scheduled and ordinary callers. Services may
/// override it per command when a domain-specific failure is recoverable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultSeverity {
    Soft,
    Hard,
}

impl Error {
    pub const fn severity(self) -> FaultSeverity {
        match self {
            Self::ServiceUnavailable { .. } | Self::UnsupportedValue { .. } => FaultSeverity::Soft,
            _ => FaultSeverity::Hard,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvocationError {
    pub error: Error,
    pub severity: FaultSeverity,
}

impl From<Error> for InvocationError {
    fn from(error: Error) -> Self {
        Self {
            error,
            severity: error.severity(),
        }
    }
}

/// Small common error vocabulary for service adapters. Domain errors can retain
/// their numeric code without making this crate depend on any service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlError {
    Unavailable,
    InvalidValue,
    UnsupportedValue,
    Failed(u32),
}

impl ControlError {
    pub const fn at(self, service: &'static str, index: usize) -> Error {
        match self {
            Self::Unavailable => Error::ServiceUnavailable { service },
            Self::InvalidValue => Error::InvalidArgumentValue { index },
            Self::UnsupportedValue => Error::UnsupportedValue { index },
            Self::Failed(code) => Error::HandlerFailed { service, code },
        }
    }
}

pub type ControlResult = core::result::Result<(), ControlError>;

/// Convert a Rust type to/from its exact internal RPC representation.
/// Enum implementations must reject unknown discriminants in `from_value`.
pub trait RpcType: Sized {
    const TYPE: Type;
    fn from_value(value: Value) -> Option<Self>;
    fn into_value(self) -> Value;
}

macro_rules! scalar {
    ($ty:ty, $variant:ident) => {
        impl RpcType for $ty {
            const TYPE: Type = Type::$variant;
            fn from_value(value: Value) -> Option<Self> {
                if let Value::$variant(value) = value {
                    Some(value)
                } else {
                    None
                }
            }
            fn into_value(self) -> Value {
                Value::$variant(self)
            }
        }
    };
}
scalar!(bool, Bool);
scalar!(u8, U8);
scalar!(u32, U32);
scalar!(i32, I32);
scalar!(u64, U64);

impl RpcType for () {
    const TYPE: Type = Type::Unit;
    fn from_value(value: Value) -> Option<Self> {
        (value == Value::Unit).then_some(())
    }
    fn into_value(self) -> Value {
        Value::Unit
    }
}

/// Opt-in metadata for replayable configuration setters. RPC itself does not
/// parse files or persist state. Services own the property mapping and order.
#[derive(Clone, Copy, Debug)]
pub struct Configuration {
    pub property: &'static str,
    pub order: u16,
    pub quiesce: Option<Value>,
    pub variants: &'static [(&'static str, u32)],
    /// Service-owned scalar validation without acquiring or mutating a service.
    pub validate: Option<fn(Value) -> bool>,
}

impl Configuration {
    pub const fn new(property: &'static str, order: u16) -> Self {
        Self {
            property,
            order,
            quiesce: None,
            variants: &[],
            validate: None,
        }
    }
}

pub struct Command<C: ?Sized> {
    pub name: &'static str,
    pub service: &'static str,
    pub arguments: &'static [Type],
    pub returns: Type,
    pub configuration: Option<Configuration>,
    handler: fn(&mut C, &[Value]) -> Result,
    classify_fault: fn(Error) -> FaultSeverity,
}

impl<C: ?Sized> Command<C> {
    pub const fn new(
        name: &'static str,
        service: &'static str,
        arguments: &'static [Type],
        returns: Type,
        handler: fn(&mut C, &[Value]) -> Result,
    ) -> Self {
        Self {
            name,
            service,
            arguments,
            returns,
            configuration: None,
            handler,
            classify_fault: Error::severity,
        }
    }

    pub const fn with_configuration(mut self, configuration: Configuration) -> Self {
        self.configuration = Some(configuration);
        self
    }

    pub const fn with_fault_classifier(mut self, classify: fn(Error) -> FaultSeverity) -> Self {
        self.classify_fault = classify;
        self
    }

    /// Static validation also checks service-owned configuration constraints.
    /// This never invokes a handler or changes service state.
    pub fn validate_parameters(&self, arguments: &[Value]) -> Result<()> {
        self.validate_arguments(arguments)?;
        if let (Some(config), [value]) = (self.configuration, arguments) {
            if config.validate.is_some_and(|validate| !validate(*value)) {
                return Err(Error::InvalidArgumentValue { index: 0 });
            }
            if let Value::Enum { value, .. } = value {
                if !config.variants.iter().any(|(_, variant)| variant == value) {
                    return Err(Error::InvalidArgumentValue { index: 0 });
                }
            }
        }
        Ok(())
    }

    pub fn invoke_classified(
        &self,
        arguments: &[Value],
        context: &mut C,
    ) -> core::result::Result<Value, InvocationError> {
        self.invoke(arguments, context)
            .map_err(|error| InvocationError {
                error,
                severity: (self.classify_fault)(error),
            })
    }

    /// Validate the signature without entering service code.
    pub fn validate_arguments(&self, arguments: &[Value]) -> Result<()> {
        if arguments.len() != self.arguments.len() {
            return Err(Error::InvalidArgumentCount {
                expected: self.arguments.len(),
                actual: arguments.len(),
            });
        }
        for (index, (value, expected)) in arguments.iter().zip(self.arguments).enumerate() {
            if value.kind() != *expected {
                return Err(Error::InvalidArgumentType {
                    index,
                    expected: *expected,
                    actual: value.kind(),
                });
            }
        }
        Ok(())
    }

    /// Validate before entering service code, including typed result metadata.
    pub fn invoke(&self, arguments: &[Value], context: &mut C) -> Result {
        self.validate_arguments(arguments)?;
        let value = (self.handler)(context, arguments)?;
        if value.kind() != self.returns {
            return Err(Error::InvalidReturnType {
                expected: self.returns,
                actual: value.kind(),
            });
        }
        Ok(value)
    }
}

/// Immutable tables assembled at compile time. The context may borrow live
/// services; neither it nor those services must have a `'static` lifetime.
pub struct Registry<'r, C: ?Sized> {
    groups: &'r [&'r [Command<C>]],
}

impl<'r, C: ?Sized> Registry<'r, C> {
    /// Use in a const/static declaration so duplicate names fail the build.
    ///
    /// ```compile_fail
    /// use raylar_rpc_service::{Command, Registry, Type, Value};
    /// const COMMAND: Command<()> = Command::new("test.x", "test", &[], Type::Unit,
    ///     |_, _| Ok(Value::Unit));
    /// const INVALID: Registry<'_, ()> = Registry::new(&[&[COMMAND, COMMAND]]);
    /// ```
    pub const fn new(groups: &'r [&'r [Command<C>]]) -> Self {
        let mut group = 0;
        while group < groups.len() {
            let mut entry = 0;
            while entry < groups[group].len() {
                let command = &groups[group][entry];
                assert!(!command.name.is_empty(), "empty RPC name");
                assert!(!command.service.is_empty(), "empty RPC service");
                if let Some(configuration) = command.configuration {
                    assert!(
                        !configuration.property.is_empty(),
                        "empty configuration property"
                    );
                    assert!(
                        command.arguments.len() == 1,
                        "configuration setters take one argument"
                    );
                    assert!(
                        matches!(command.returns, Type::Unit),
                        "configuration setters return unit"
                    );
                }
                let mut previous_group = 0;
                while previous_group <= group {
                    let limit = if previous_group == group {
                        entry
                    } else {
                        groups[previous_group].len()
                    };
                    let mut previous = 0;
                    while previous < limit {
                        assert!(
                            !same_name(command.name, groups[previous_group][previous].name),
                            "duplicate RPC name"
                        );
                        if let (Some(left), Some(right)) = (
                            command.configuration,
                            groups[previous_group][previous].configuration,
                        ) {
                            assert!(
                                !same_name(left.property, right.property),
                                "duplicate configuration property"
                            );
                        }
                        previous += 1;
                    }
                    previous_group += 1;
                }
                entry += 1;
            }
            group += 1;
        }
        Self { groups }
    }

    pub fn commands(&self) -> impl Iterator<Item = &Command<C>> {
        self.groups.iter().flat_map(|group| group.iter())
    }

    pub fn resolve(&self, name: &str) -> Option<&Command<C>> {
        self.commands().find(|command| command.name == name)
    }

    pub fn invoke(&self, name: &str, arguments: &[Value], context: &mut C) -> Result {
        self.resolve(name)
            .ok_or(Error::UnknownCommand)?
            .invoke(arguments, context)
    }

    pub fn invoke_classified(
        &self,
        name: &str,
        arguments: &[Value],
        context: &mut C,
    ) -> core::result::Result<Value, InvocationError> {
        self.resolve(name)
            .ok_or_else(|| InvocationError::from(Error::UnknownCommand))?
            .invoke_classified(arguments, context)
    }
}

const fn same_name(left: &str, right: &str) -> bool {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    if left.len() != right.len() {
        return false;
    }
    let mut index = 0;
    while index < left.len() {
        if left[index] != right[index] {
            return false;
        }
        index += 1;
    }
    true
}

/// Declare a typed command beside its service. Signature metadata and decoding
/// are derived from the same Rust types, and the handler is checked by rustc.
#[macro_export]
macro_rules! rpc_command {
    ($name:literal, $service:literal, $context:ty, $handler:path,
        ($($arg:ident: $ty:ty),* $(,)?) -> $returns:ty) => {
        $crate::Command::<$context>::new(
            $name, $service, &[$(<$ty as $crate::RpcType>::TYPE),*],
            <$returns as $crate::RpcType>::TYPE,
            |context, _arguments| {
                let mut _index = 0;
                $(
                    let $arg = <$ty as $crate::RpcType>::from_value(_arguments[_index])
                        .ok_or($crate::Error::InvalidArgumentValue { index: _index })?;
                    _index += 1;
                )*
                let result: $returns = $handler(context, $($arg),*)?;
                Ok(<$returns as $crate::RpcType>::into_value(result))
            },
        )
    };
}

#[cfg(test)]
mod tests;
