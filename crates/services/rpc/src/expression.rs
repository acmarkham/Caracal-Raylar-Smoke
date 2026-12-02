//! Restricted RPC expressions: a registered name, parentheses and scalar
//! literals. No evaluation, nesting, allocation or service invocation.
use crate::{Error, Registry, Result, Type, Value};

pub const MAX_ARGUMENTS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Call {
    pub name: &'static str,
    arguments: [Value; MAX_ARGUMENTS],
    length: usize,
}

impl Call {
    pub fn arguments(&self) -> &[Value] {
        &self.arguments[..self.length]
    }

    pub fn new(name: &'static str, arguments: &[Value]) -> Result<Self> {
        if arguments.len() > MAX_ARGUMENTS {
            return Err(Error::InvalidExpression);
        }
        let mut call = Self {
            name,
            arguments: [Value::Unit; MAX_ARGUMENTS],
            length: arguments.len(),
        };
        call.arguments[..arguments.len()].copy_from_slice(arguments);
        Ok(call)
    }
}

impl<C: ?Sized> Registry<'_, C> {
    pub fn parse(&self, expression: &str) -> Result<Call> {
        let expression = expression.trim();
        let (name, tail) = expression.split_once('(').ok_or(Error::InvalidExpression)?;
        let command = self.resolve(name.trim()).ok_or(Error::UnknownCommand)?;
        let body = tail
            .strip_suffix(')')
            .ok_or(Error::InvalidExpression)?
            .trim();
        let mut call = Call::new(command.name, &[])?;
        if !body.is_empty() {
            for (index, literal) in body.split(',').enumerate() {
                let expected = command
                    .arguments
                    .get(index)
                    .ok_or(Error::InvalidExpression)?;
                if index >= MAX_ARGUMENTS {
                    return Err(Error::InvalidExpression);
                }
                let literal = literal.trim();
                let invalid = || Error::InvalidArgumentValue { index };
                let value = match expected {
                    Type::Bool => match literal {
                        "true" => Value::Bool(true),
                        "false" => Value::Bool(false),
                        _ => return Err(invalid()),
                    },
                    Type::U8 => Value::U8(literal.parse().map_err(|_| invalid())?),
                    Type::U32 => Value::U32(literal.parse().map_err(|_| invalid())?),
                    Type::I32 => Value::I32(literal.parse().map_err(|_| invalid())?),
                    Type::U64 => Value::U64(literal.parse().map_err(|_| invalid())?),
                    Type::Unit if literal == "()" => Value::Unit,
                    Type::Enum(kind) => {
                        let variants = command
                            .configuration
                            .filter(|_| command.arguments.len() == 1)
                            .map(|config| config.variants)
                            .ok_or_else(invalid)?;
                        let text = if literal.starts_with('"') {
                            literal
                                .strip_prefix('"')
                                .and_then(|text| text.strip_suffix('"'))
                                .ok_or_else(invalid)?
                        } else {
                            literal
                        };
                        let value = variants
                            .iter()
                            .find(|(name, _)| *name == text)
                            .map(|(_, value)| *value)
                            .ok_or_else(invalid)?;
                        Value::Enum { kind, value }
                    }
                    _ => return Err(invalid()),
                };
                call.arguments[index] = value;
                call.length += 1;
            }
        }
        command.validate_parameters(call.arguments())?;
        Ok(call)
    }
}
