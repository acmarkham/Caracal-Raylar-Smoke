use crate::{Error, Result, MAX_PROPERTIES};
use heapless::Vec;
use raylar_rpc_service::{Command, Registry, Type, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setting {
    pub property: &'static str,
    pub value: Value,
}

impl Setting {
    pub const fn new(property: &'static str, value: Value) -> Self {
        Self { property, value }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    settings: Vec<Setting, MAX_PROPERTIES>,
    pub(crate) schedule: Option<raylar_scheduler_service::Schedule>,
}

impl Snapshot {
    pub fn new(settings: &[Setting]) -> Result<Self> {
        let mut result = Self::default();
        for &setting in settings {
            result.assign(setting, false)?;
        }
        Ok(result)
    }

    pub fn settings(&self) -> &[Setting] {
        &self.settings
    }
    pub fn schedule(&self) -> Option<&raylar_scheduler_service::Schedule> {
        self.schedule.as_ref()
    }

    pub fn with_schedule(mut self, schedule: raylar_scheduler_service::Schedule) -> Self {
        self.schedule = Some(schedule);
        self
    }
    pub fn get(&self, property: &str) -> Option<Value> {
        self.settings
            .iter()
            .find(|setting| setting.property == property)
            .map(|setting| setting.value)
    }

    pub(crate) fn assign(&mut self, setting: Setting, replace: bool) -> Result<()> {
        if let Some(old) = self
            .settings
            .iter_mut()
            .find(|old| old.property == setting.property)
        {
            if !replace {
                return Err(Error::Duplicate(setting.property));
            }
            *old = setting;
        } else {
            self.settings.push(setting).map_err(|_| Error::Capacity)?;
        }
        self.settings
            .sort_unstable_by_key(|setting| setting.property);
        Ok(())
    }

    pub fn plan<'r, C: ?Sized>(&self, registry: &'r Registry<'_, C>) -> Result<Plan<'r, C>> {
        if let Some(schedule) = &self.schedule {
            schedule.validate(registry)?;
        }
        let mut actions = Vec::<_, MAX_PROPERTIES>::new();
        for setting in &self.settings {
            let command =
                property(registry, setting.property).ok_or(Error::UnknownField { offset: 0 })?;
            validate_value(command, setting.value)?;
            actions
                .push((command, setting.value))
                .map_err(|_| Error::Capacity)?;
        }
        for command in registry.commands() {
            if let Some(config) = command.configuration {
                if self.get(config.property).is_none() {
                    return Err(Error::Missing(config.property));
                }
            }
        }
        actions.sort_unstable_by_key(|(command, _)| {
            let config = command.configuration.unwrap();
            (config.order, config.property)
        });
        Ok(Plan { actions })
    }
}

pub fn property<'a, C: ?Sized>(
    registry: &'a Registry<'_, C>,
    name: &str,
) -> Option<&'a Command<C>> {
    registry.commands().find(|command| {
        command
            .configuration
            .is_some_and(|config| config.property == name)
    })
}

pub(crate) fn validate_value<C: ?Sized>(command: &Command<C>, value: Value) -> Result<()> {
    let config = command.configuration.ok_or(Error::NotConfigurationSetter)?;
    for value in core::iter::once(value).chain(config.quiesce) {
        command
            .validate_arguments(&[value])
            .map_err(|error| Error::Rpc {
                command: command.name,
                error,
            })?;
        if config.validate.is_some_and(|validate| !validate(value)) {
            return Err(Error::InvalidValue(config.property));
        }
        if let Value::Enum { value, .. } = value {
            if !config.variants.iter().any(|(_, variant)| *variant == value) {
                return Err(Error::InvalidValue(config.property));
            }
        }
    }
    Ok(())
}

pub struct Plan<'a, C: ?Sized> {
    actions: Vec<(&'a Command<C>, Value), MAX_PROPERTIES>,
}

impl<C: ?Sized> Plan<'_, C> {
    pub fn execute(&self, context: &mut C) -> Result<()> {
        self.quiesce(context)?;
        for &(command, value) in &self.actions {
            command
                .invoke(&[value], context)
                .map_err(|error| Error::Rpc {
                    command: command.name,
                    error,
                })?;
        }
        Ok(())
    }

    pub fn quiesce(&self, context: &mut C) -> Result<()> {
        for &(command, _) in &self.actions {
            if let Some(value) = command.configuration.and_then(|config| config.quiesce) {
                command
                    .invoke(&[value], context)
                    .map_err(|error| Error::Rpc {
                        command: command.name,
                        error,
                    })?;
            }
        }
        Ok(())
    }
}

pub(crate) fn scalar<C: ?Sized>(
    command: &Command<C>,
    boolean: Option<bool>,
    integer: Option<u64>,
    string: Option<&str>,
) -> Result<Value> {
    let config = command.configuration.ok_or(Error::NotConfigurationSetter)?;
    let value = match command.arguments {
        [Type::Bool] => boolean.map(Value::Bool),
        [Type::U8] => integer
            .and_then(|value| value.try_into().ok())
            .map(Value::U8),
        [Type::U32] => integer
            .and_then(|value| value.try_into().ok())
            .map(Value::U32),
        [Type::U64] => integer.map(Value::U64),
        [Type::Enum(kind)] => string
            .and_then(|text| config.variants.iter().find(|(name, _)| *name == text))
            .map(|(_, value)| Value::Enum {
                kind,
                value: *value,
            }),
        _ => None,
    }
    .ok_or(Error::InvalidValue(config.property))?;
    validate_value(command, value)?;
    Ok(value)
}
