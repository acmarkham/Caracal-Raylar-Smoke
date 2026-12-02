use crate::{Error, Repeat, Result, FORMAT_VERSION};
use heapless::Vec;
use raylar_rpc_service::{Call, Registry, Type, Value, MAX_ARGUMENTS};

pub const MAX_STATES: usize = 16;
pub const MAX_SLOTS: usize = 256;
pub const MAX_CHAIN_COMMANDS: usize = 8;
/// Shared by all entry/exit chains. Oversized schedules are rejected at load.
pub const MAX_COMMAND_BYTES: usize = 256;
pub const MAX_SCHEDULE_BYTES: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Entry,
    Exit,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Chain {
    start: u16,
    end: u16,
    count: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct State {
    start: u16,
    split: u16,
    end: u16,
    entry_count: u8,
    exit_count: u8,
}

impl State {
    fn chains(self) -> [Chain; 2] {
        [
            Chain {
                start: self.start,
                end: self.split,
                count: self.entry_count,
            },
            Chain {
                start: self.split,
                end: self.end,
                count: self.exit_count,
            },
        ]
    }
}

#[derive(Clone, Debug)]
pub struct Schedule {
    pub format_version: u16,
    pub revision: u32,
    pub enabled: bool,
    pub repeat: Repeat,
    pub slots_per_period: u16,
    slots: Vec<u8, { MAX_SLOTS / 2 }>,
    states: [Option<State>; MAX_STATES],
    commands: Vec<u8, MAX_COMMAND_BYTES>,
}

// Equality is canonical, independent of JSON state-definition order/arena offsets.
impl PartialEq for Schedule {
    fn eq(&self, other: &Self) -> bool {
        self.encode() == other.encode()
    }
}
impl Eq for Schedule {}

impl Schedule {
    pub fn new(revision: u32, enabled: bool, repeat: Repeat, slots_per_period: u16) -> Self {
        Self {
            format_version: FORMAT_VERSION,
            revision,
            enabled,
            repeat,
            slots_per_period,
            slots: Vec::new(),
            states: [None; MAX_STATES],
            commands: Vec::new(),
        }
    }
    pub fn state_count(&self) -> usize {
        self.states.iter().flatten().count()
    }
    pub fn has_state(&self, id: u8) -> bool {
        self.states
            .get(usize::from(id))
            .is_some_and(Option::is_some)
    }
    pub fn set_slots(&mut self, states: &[u8]) -> Result<()> {
        if states.len() != usize::from(self.slots_per_period) || states.len() > MAX_SLOTS {
            return Err(Error::InvalidSlots);
        }
        self.slots.clear();
        for pair in states.chunks(2) {
            if pair.iter().any(|state| usize::from(*state) >= MAX_STATES) {
                return Err(Error::InvalidState);
            }
            self.slots
                .push((pair[0] << 4) | pair.get(1).copied().unwrap_or(0))
                .map_err(|_| Error::Capacity)?;
        }
        Ok(())
    }
    pub fn state_at(&self, slot: u16) -> Result<u8> {
        if slot >= self.slots_per_period {
            return Err(Error::InvalidSlots);
        }
        let byte = *self
            .slots
            .get(usize::from(slot) / 2)
            .ok_or(Error::InvalidSlots)?;
        Ok(if slot % 2 == 0 { byte >> 4 } else { byte & 15 })
    }
    pub fn define_state(&mut self, id: u8, entry: &[Call], exit: &[Call]) -> Result<()> {
        let index = usize::from(id);
        if index >= MAX_STATES {
            return Err(Error::InvalidState);
        }
        if self.states[index].is_some() {
            return Err(Error::DuplicateState);
        }
        let previous = self.commands.len();
        let result = (|| {
            let entry = self.append_chain(entry)?;
            let exit = self.append_chain(exit)?;
            Ok(State {
                start: entry.start,
                split: entry.end,
                end: exit.end,
                entry_count: entry.count,
                exit_count: exit.count,
            })
        })();
        match result {
            Ok(state) => {
                self.states[index] = Some(state);
                Ok(())
            }
            Err(error) => {
                self.commands.truncate(previous);
                Err(error)
            }
        }
    }
    fn append_chain(&mut self, calls: &[Call]) -> Result<Chain> {
        if calls.len() > MAX_CHAIN_COMMANDS {
            return Err(Error::Capacity);
        }
        let start = self.commands.len() as u16;
        for call in calls {
            encode_call(&mut self.commands, call)?;
        }
        Ok(Chain {
            start,
            end: self.commands.len() as u16,
            count: calls.len() as u8,
        })
    }
    pub fn calls<'a, C: ?Sized>(
        &'a self,
        state: u8,
        phase: Phase,
        registry: &'a Registry<'_, C>,
    ) -> Result<Calls<'a, C>> {
        let state = self
            .states
            .get(usize::from(state))
            .copied()
            .flatten()
            .ok_or(Error::MissingState)?;
        let chain = state.chains()[match phase {
            Phase::Entry => 0,
            Phase::Exit => 1,
        }];
        Ok(Calls {
            cursor: Binary::new(&self.commands[usize::from(chain.start)..usize::from(chain.end)]),
            remaining: chain.count,
            registry,
        })
    }
    pub fn validate<C: ?Sized>(&self, registry: &Registry<'_, C>) -> Result<()> {
        if self.format_version != FORMAT_VERSION {
            return Err(Error::UnsupportedFormat);
        }
        if usize::from(self.slots_per_period) > MAX_SLOTS
            || (self.enabled && self.slots_per_period == 0)
            || self.slots.len() != usize::from(self.slots_per_period).div_ceil(2)
        {
            return Err(Error::InvalidSlots);
        }
        for slot in 0..self.slots_per_period {
            if !self.has_state(self.state_at(slot)?) {
                return Err(Error::MissingState);
            }
        }
        for id in 0..MAX_STATES as u8 {
            if self.has_state(id) {
                for phase in [Phase::Entry, Phase::Exit] {
                    for call in self.calls(id, phase, registry)? {
                        call?;
                    }
                }
            }
        }
        self.encode()?;
        Ok(())
    }
    fn payload(&self) -> Result<Vec<u8, MAX_SCHEDULE_BYTES>> {
        let mut bytes = Vec::new();
        put(&mut bytes, &self.format_version.to_le_bytes())?;
        put(&mut bytes, &self.revision.to_le_bytes())?;
        put(&mut bytes, &[u8::from(self.enabled), self.repeat as u8])?;
        put(&mut bytes, &self.slots_per_period.to_le_bytes())?;
        put(&mut bytes, &self.slots)?;
        put(&mut bytes, &[self.state_count() as u8])?;
        for (id, state) in self.states.iter().enumerate() {
            if let Some(state) = state {
                put(&mut bytes, &[id as u8])?;
                for chain in state.chains() {
                    put(&mut bytes, &[chain.count])?;
                    put(
                        &mut bytes,
                        &self.commands[usize::from(chain.start)..usize::from(chain.end)],
                    )?;
                }
            }
        }
        Ok(bytes)
    }
    pub fn checksum(&self) -> Result<u32> {
        Ok(crc32(&self.payload()?))
    }
    pub fn encode(&self) -> Result<Vec<u8, MAX_SCHEDULE_BYTES>> {
        let mut bytes = self.payload()?;
        let crc = crc32(&bytes);
        put(&mut bytes, &crc.to_le_bytes())?;
        Ok(bytes)
    }
    pub fn decode<C: ?Sized>(bytes: &[u8], registry: &Registry<'_, C>) -> Result<Self> {
        let payload_length = bytes.len().checked_sub(4).ok_or(Error::Corrupt)?;
        if crc32(&bytes[..payload_length])
            != u32::from_le_bytes(bytes[payload_length..].try_into().unwrap())
        {
            return Err(Error::Checksum);
        }
        let mut cursor = Binary::new(&bytes[..payload_length]);
        let format = cursor.u16()?;
        if format != FORMAT_VERSION {
            return Err(Error::UnsupportedFormat);
        }
        let revision = cursor.u32()?;
        let enabled = match cursor.byte()? {
            0 => false,
            1 => true,
            _ => return Err(Error::Corrupt),
        };
        let repeat = Repeat::decode(cursor.byte()?)?;
        let count = cursor.u16()?;
        if usize::from(count) > MAX_SLOTS {
            return Err(Error::InvalidSlots);
        }
        let mut schedule = Self::new(revision, enabled, repeat, count);
        schedule
            .slots
            .extend_from_slice(cursor.take(usize::from(count).div_ceil(2))?)
            .map_err(|_| Error::Capacity)?;
        if count % 2 != 0 && schedule.slots.last().is_some_and(|byte| byte & 15 != 0) {
            return Err(Error::Corrupt);
        }
        let states = cursor.byte()?;
        if usize::from(states) > MAX_STATES {
            return Err(Error::InvalidState);
        }
        for _ in 0..states {
            let id = cursor.byte()?;
            let mut chains = [Vec::<Call, MAX_CHAIN_COMMANDS>::new(), Vec::new()];
            for chain in &mut chains {
                let count = cursor.byte()?;
                if usize::from(count) > MAX_CHAIN_COMMANDS {
                    return Err(Error::Capacity);
                }
                for _ in 0..count {
                    chain
                        .push(decode_call(&mut cursor, registry)?)
                        .map_err(|_| Error::Capacity)?;
                }
            }
            schedule.define_state(id, &chains[0], &chains[1])?;
        }
        if !cursor.done() {
            return Err(Error::Corrupt);
        }
        schedule.validate(registry)?;
        // Enforce one canonical ordering/representation in persisted records.
        if schedule.encode()?.as_slice() != bytes {
            return Err(Error::Corrupt);
        }
        Ok(schedule)
    }
}

pub struct Calls<'a, C: ?Sized> {
    cursor: Binary<'a>,
    remaining: u8,
    registry: &'a Registry<'a, C>,
}
impl<C: ?Sized> Iterator for Calls<'_, C> {
    type Item = Result<Call>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        let result = decode_call(&mut self.cursor, self.registry).and_then(|call| {
            if self.remaining == 0 && !self.cursor.done() {
                Err(Error::Corrupt)
            } else {
                Ok(call)
            }
        });
        if result.is_err() {
            self.remaining = 0;
        }
        Some(result)
    }
}

fn encode_call<const N: usize>(bytes: &mut Vec<u8, N>, call: &Call) -> Result<()> {
    text(bytes, call.name)?;
    put(bytes, &[call.arguments().len() as u8])?;
    for value in call.arguments() {
        match value {
            Value::Unit => put(bytes, &[0])?,
            Value::Bool(value) => put(bytes, &[1, u8::from(*value)])?,
            Value::U8(value) => put(bytes, &[2, *value])?,
            Value::U32(value) => {
                put(bytes, &[3])?;
                put(bytes, &value.to_le_bytes())?;
            }
            Value::I32(value) => {
                put(bytes, &[4])?;
                put(bytes, &value.to_le_bytes())?;
            }
            Value::U64(value) => {
                put(bytes, &[5])?;
                put(bytes, &value.to_le_bytes())?;
            }
            Value::Enum { kind, value } => {
                put(bytes, &[6])?;
                text(bytes, kind)?;
                put(bytes, &value.to_le_bytes())?;
            }
        }
    }
    Ok(())
}
pub(crate) fn decode_call<C: ?Sized>(
    cursor: &mut Binary<'_>,
    registry: &Registry<'_, C>,
) -> Result<Call> {
    let command = registry
        .resolve(cursor.text()?)
        .ok_or(raylar_rpc_service::Error::UnknownCommand)?;
    let count = usize::from(cursor.byte()?);
    if count > MAX_ARGUMENTS {
        return Err(Error::Capacity);
    }
    let mut arguments = [Value::Unit; MAX_ARGUMENTS];
    for (index, value) in arguments[..count].iter_mut().enumerate() {
        *value = match cursor.byte()? {
            0 => Value::Unit,
            1 => Value::Bool(match cursor.byte()? {
                0 => false,
                1 => true,
                _ => return Err(Error::Corrupt),
            }),
            2 => Value::U8(cursor.byte()?),
            3 => Value::U32(cursor.u32()?),
            4 => Value::I32(cursor.u32()? as i32),
            5 => Value::U64(u64::from_le_bytes(cursor.take(8)?.try_into().unwrap())),
            6 => {
                let kind = cursor.text()?;
                let Some(Type::Enum(expected)) = command.arguments.get(index) else {
                    return Err(Error::Corrupt);
                };
                if kind != *expected {
                    return Err(Error::Corrupt);
                }
                Value::Enum {
                    kind: expected,
                    value: cursor.u32()?,
                }
            }
            _ => return Err(Error::Corrupt),
        };
    }
    command.validate_parameters(&arguments[..count])?;
    Ok(Call::new(command.name, &arguments[..count])?)
}
fn put<const N: usize>(bytes: &mut Vec<u8, N>, data: &[u8]) -> Result<()> {
    bytes.extend_from_slice(data).map_err(|_| Error::Capacity)
}
fn text<const N: usize>(bytes: &mut Vec<u8, N>, text: &str) -> Result<()> {
    put(
        bytes,
        &[u8::try_from(text.len()).map_err(|_| Error::Capacity)?],
    )?;
    put(bytes, text.as_bytes())
}
pub(crate) struct Binary<'a> {
    bytes: &'a [u8],
    pub(crate) position: usize,
}
impl<'a> Binary<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }
    pub(crate) fn done(&self) -> bool {
        self.position == self.bytes.len()
    }
    pub(crate) fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self.position.checked_add(count).ok_or(Error::Corrupt)?;
        let bytes = self.bytes.get(self.position..end).ok_or(Error::Corrupt)?;
        self.position = end;
        Ok(bytes)
    }
    pub(crate) fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    pub(crate) fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    pub(crate) fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn text(&mut self) -> Result<&'a str> {
        let length = usize::from(self.byte()?);
        core::str::from_utf8(self.take(length)?).map_err(|_| Error::Corrupt)
    }
}
/// CRC-32/ISO-HDLC: reflected 0xEDB88320, init/xorout 0xFFFFFFFF.
pub(crate) fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}
