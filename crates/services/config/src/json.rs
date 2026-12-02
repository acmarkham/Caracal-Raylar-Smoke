use crate::{
    snapshot::{property, scalar},
    Error, Result, Setting, Snapshot, MAX_CONFIG_BYTES, MAX_PROPERTIES, SCHEMA_VERSION,
};
use heapless::{String, Vec};
use raylar_rpc_service::{Command, Registry, Value};

pub(crate) struct Cursor<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) position: usize,
}

impl<'a> Cursor<'a> {
    pub(crate) fn error(&self) -> Error {
        Error::Syntax {
            offset: self.position,
        }
    }
    fn space(&mut self) {
        while self
            .bytes
            .get(self.position)
            .is_some_and(|byte| matches!(byte, b' ' | b'\n' | b'\r' | b'\t'))
        {
            self.position += 1;
        }
    }
    pub(crate) fn take(&mut self, byte: u8) -> bool {
        self.space();
        if self.bytes.get(self.position) == Some(&byte) {
            self.position += 1;
            true
        } else {
            false
        }
    }
    pub(crate) fn expect(&mut self, byte: u8) -> Result<()> {
        if self.take(byte) {
            Ok(())
        } else {
            Err(self.error())
        }
    }
    fn done(&mut self) -> Result<()> {
        self.space();
        if self.position == self.bytes.len() {
            Ok(())
        } else {
            Err(self.error())
        }
    }
    fn hex(&mut self) -> Result<u32> {
        let mut value = 0;
        for _ in 0..4 {
            let byte = *self.bytes.get(self.position).ok_or(self.error())?;
            let digit = (byte as char).to_digit(16).ok_or(self.error())?;
            value = value * 16 + digit;
            self.position += 1;
        }
        Ok(value)
    }
    pub(crate) fn string(&mut self) -> Result<String<256>> {
        self.expect(b'"')?;
        let mut result = String::new();
        loop {
            let byte = *self.bytes.get(self.position).ok_or(self.error())?;
            self.position += 1;
            match byte {
                b'"' => return Ok(result),
                b'\\' => {
                    let escape = *self.bytes.get(self.position).ok_or(self.error())?;
                    self.position += 1;
                    let character = match escape {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let mut code = self.hex()?;
                            if (0xd800..=0xdbff).contains(&code) {
                                // Whitespace is forbidden inside a surrogate pair.
                                if self.bytes.get(self.position..self.position + 2) != Some(b"\\u")
                                {
                                    return Err(self.error());
                                }
                                self.position += 2;
                                let low = self.hex()?;
                                if !(0xdc00..=0xdfff).contains(&low) {
                                    return Err(self.error());
                                }
                                code = 0x10000 + ((code - 0xd800) << 10) + low - 0xdc00;
                            }
                            char::from_u32(code).ok_or(self.error())?
                        }
                        _ => return Err(self.error()),
                    };
                    result.push(character).map_err(|_| Error::Capacity)?;
                }
                0..=31 => return Err(self.error()),
                32..=127 => result.push(byte as char).map_err(|_| Error::Capacity)?,
                _ => {
                    self.position -= 1;
                    let text = core::str::from_utf8(&self.bytes[self.position..])
                        .map_err(|_| self.error())?;
                    let character = text.chars().next().ok_or(self.error())?;
                    self.position += character.len_utf8();
                    result.push(character).map_err(|_| Error::Capacity)?;
                }
            }
        }
    }
    pub(crate) fn integer(&mut self) -> Result<u64> {
        self.space();
        let start = self.position;
        let mut value = 0u64;
        while let Some(byte @ b'0'..=b'9') = self.bytes.get(self.position) {
            value = value
                .checked_mul(10)
                .and_then(|value| value.checked_add(u64::from(*byte - b'0')))
                .ok_or(self.error())?;
            self.position += 1;
        }
        if self.position == start || (self.position > start + 1 && self.bytes[start] == b'0') {
            return Err(self.error());
        }
        Ok(value)
    }
    fn value<C: ?Sized>(&mut self, command: &Command<C>) -> Result<Value> {
        self.space();
        if self.bytes.get(self.position) == Some(&b'"') {
            let text = self.string()?;
            scalar(command, None, None, Some(text.as_str()))
        } else if self.bytes[self.position..].starts_with(b"true") {
            self.position += 4;
            scalar(command, Some(true), None, None)
        } else if self.bytes[self.position..].starts_with(b"false") {
            self.position += 5;
            scalar(command, Some(false), None, None)
        } else {
            let value = self.integer()?;
            scalar(command, None, Some(value), None)
        }
    }
}

pub(crate) fn parse<C: ?Sized>(
    bytes: &[u8],
    defaults: &Snapshot,
    registry: &Registry<'_, C>,
) -> Result<Snapshot> {
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(Error::Capacity);
    }
    core::str::from_utf8(bytes).map_err(|error| Error::Syntax {
        offset: error.valid_up_to(),
    })?;
    let mut cursor = Cursor { bytes, position: 0 };
    let mut overrides = Snapshot::default();
    let mut seen = Vec::<&'static str, 19>::new();
    let mut schema = false;
    cursor.expect(b'{')?;
    if !cursor.take(b'}') {
        loop {
            let offset = cursor.position;
            let key = cursor.string()?;
            // Intern known root keys in service-owned static metadata rather
            // than keeping eighteen full string buffers on the boot stack.
            let root = match key.as_str() {
                "schema_version" => "schema_version",
                "rpc_calls" => "rpc_calls",
                "schedule" => "schedule",
                _ => registry
                    .commands()
                    .filter_map(|command| command.configuration)
                    .filter_map(|config| config.property.split_once('.').map(|(root, _)| root))
                    .find(|root| *root == key.as_str())
                    .ok_or(Error::UnknownField { offset })?,
            };
            if seen.contains(&root) {
                return Err(Error::Syntax { offset });
            }
            seen.push(root).map_err(|_| Error::Capacity)?;
            cursor.expect(b':')?;
            match root {
                "schema_version" => {
                    if cursor.integer()? != u64::from(SCHEMA_VERSION) {
                        return Err(Error::UnsupportedSchema);
                    }
                    schema = true;
                }
                "rpc_calls" => calls(&mut cursor, &mut overrides, registry)?,
                "schedule" => {
                    overrides.schedule = Some(crate::schedule_json::parse(&mut cursor, registry)?)
                }
                _ => {
                    properties(&mut cursor, root, &mut overrides, registry)?;
                }
            }
            if cursor.take(b'}') {
                break;
            }
            cursor.expect(b',')?;
        }
    }
    cursor.done()?;
    if !schema {
        return Err(Error::UnsupportedSchema);
    }
    let mut candidate = defaults.clone();
    for &setting in overrides.settings() {
        candidate.assign(setting, true)?;
    }
    // New SD input starts from firmware defaults, including a disabled schedule.
    if overrides.schedule.is_some() {
        candidate.schedule = overrides.schedule;
    }
    Ok(candidate)
}

fn properties<C: ?Sized>(
    cursor: &mut Cursor<'_>,
    namespace: &str,
    overrides: &mut Snapshot,
    registry: &Registry<'_, C>,
) -> Result<()> {
    cursor.expect(b'{')?;
    if cursor.take(b'}') {
        return Ok(());
    }
    loop {
        let offset = cursor.position;
        let key = cursor.string()?;
        cursor.expect(b':')?;
        let mut path = String::<256>::new();
        path.push_str(namespace).map_err(|_| Error::Capacity)?;
        path.push('.').map_err(|_| Error::Capacity)?;
        path.push_str(key.as_str()).map_err(|_| Error::Capacity)?;
        let command = property(registry, path.as_str()).ok_or(Error::UnknownField { offset })?;
        let value = cursor.value(command)?;
        overrides.assign(
            Setting::new(command.configuration.unwrap().property, value),
            false,
        )?;
        if cursor.take(b'}') {
            return Ok(());
        }
        cursor.expect(b',')?;
    }
}

fn calls<C: ?Sized>(
    cursor: &mut Cursor<'_>,
    overrides: &mut Snapshot,
    registry: &Registry<'_, C>,
) -> Result<()> {
    cursor.expect(b'[')?;
    if cursor.take(b']') {
        return Ok(());
    }
    let mut count = 0;
    loop {
        count += 1;
        if count > MAX_PROPERTIES {
            return Err(Error::Capacity);
        }
        cursor.expect(b'{')?;
        let offset = cursor.position;
        if cursor.string()?.as_str() != "rpc" {
            return Err(Error::UnknownField { offset });
        }
        cursor.expect(b':')?;
        let expression = cursor.string()?;
        cursor.expect(b'}')?;
        let mut call = Cursor {
            bytes: expression.as_bytes(),
            position: 0,
        };
        call.space();
        let start = call.position;
        while call
            .bytes
            .get(call.position)
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_'))
        {
            call.position += 1;
        }
        let name =
            core::str::from_utf8(&call.bytes[start..call.position]).map_err(|_| call.error())?;
        let command = registry.resolve(name).ok_or(Error::UnknownCommand)?;
        let config = command.configuration.ok_or(Error::NotConfigurationSetter)?;
        call.expect(b'(')?;
        let value = call.value(command)?;
        call.expect(b')')?;
        call.done()?;
        overrides.assign(Setting::new(config.property, value), false)?;
        if cursor.take(b']') {
            return Ok(());
        }
        cursor.expect(b',')?;
    }
}
