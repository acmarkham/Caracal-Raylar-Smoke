//! Immutable, allocation-free view of canonical schedule bytes. Firmware lends
//! a slice of memory-mapped configuration flash or a compiled .rodata object.
use crate::{
    model::{crc32, decode_call, Binary},
    Error, Phase, Repeat, Result, FORMAT_VERSION, MAX_CHAIN_COMMANDS, MAX_COMMAND_BYTES,
    MAX_SCHEDULE_BYTES, MAX_SLOTS, MAX_STATES,
};
use raylar_rpc_service::{Call, Registry};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScheduleView<'a> {
    bytes: &'a [u8],
}

impl<'a> ScheduleView<'a> {
    pub fn new<C: ?Sized>(bytes: &'a [u8], registry: &Registry<'_, C>) -> Result<Self> {
        if !(15..=MAX_SCHEDULE_BYTES).contains(&bytes.len()) {
            return Err(Error::Corrupt);
        }
        let payload = &bytes[..bytes.len() - 4];
        if crc32(payload) != u32::from_le_bytes(bytes[bytes.len() - 4..].try_into().unwrap()) {
            return Err(Error::Checksum);
        }
        let mut cursor = Binary::new(payload);
        if cursor.u16()? != FORMAT_VERSION {
            return Err(Error::UnsupportedFormat);
        }
        cursor.u32()?;
        let enabled = match cursor.byte()? {
            0 => false,
            1 => true,
            _ => return Err(Error::Corrupt),
        };
        Repeat::decode(cursor.byte()?)?;
        let slots = usize::from(cursor.u16()?);
        if slots > MAX_SLOTS || (enabled && slots == 0) {
            return Err(Error::InvalidSlots);
        }
        let packed = cursor.take(slots.div_ceil(2))?;
        if slots % 2 != 0 && packed.last().is_some_and(|byte| byte & 15 != 0) {
            return Err(Error::Corrupt);
        }
        let mut referenced = 0u16;
        for slot in 0..slots {
            referenced |= 1
                << if slot % 2 == 0 {
                    packed[slot / 2] >> 4
                } else {
                    packed[slot / 2] & 15
                };
        }
        let states = usize::from(cursor.byte()?);
        if states > MAX_STATES {
            return Err(Error::InvalidState);
        }
        let mut defined = 0u16;
        let mut previous = None;
        let mut command_bytes = 0;
        for _ in 0..states {
            let id = cursor.byte()?;
            if usize::from(id) >= MAX_STATES {
                return Err(Error::InvalidState);
            }
            if previous.is_some_and(|old| old >= id) {
                return Err(Error::Corrupt);
            }
            previous = Some(id);
            defined |= 1 << id;
            for _ in 0..2 {
                let count = usize::from(cursor.byte()?);
                if count > MAX_CHAIN_COMMANDS {
                    return Err(Error::Capacity);
                }
                let start = cursor.position;
                for _ in 0..count {
                    decode_call(&mut cursor, registry)?;
                }
                command_bytes += cursor.position - start;
            }
        }
        if command_bytes > MAX_COMMAND_BYTES {
            return Err(Error::Capacity);
        }
        if referenced & !defined != 0 {
            return Err(Error::MissingState);
        }
        if !cursor.done() {
            return Err(Error::Corrupt);
        }
        Ok(Self { bytes })
    }
    pub fn as_bytes(self) -> &'a [u8] {
        self.bytes
    }
    pub fn format_version(self) -> u16 {
        u16::from_le_bytes(self.bytes[..2].try_into().unwrap())
    }
    pub fn revision(self) -> u32 {
        u32::from_le_bytes(self.bytes[2..6].try_into().unwrap())
    }
    pub fn enabled(self) -> bool {
        self.bytes[6] == 1
    }
    pub fn repeat(self) -> Repeat {
        Repeat::decode(self.bytes[7]).unwrap()
    }
    pub fn slots_per_period(self) -> u16 {
        u16::from_le_bytes(self.bytes[8..10].try_into().unwrap())
    }
    pub fn state_count(self) -> usize {
        usize::from(self.bytes[self.states_offset()])
    }
    pub fn checksum(self) -> u32 {
        u32::from_le_bytes(self.bytes[self.bytes.len() - 4..].try_into().unwrap())
    }
    fn states_offset(self) -> usize {
        10 + usize::from(self.slots_per_period()).div_ceil(2)
    }
    pub fn state_at(self, slot: u16) -> Result<u8> {
        if slot >= self.slots_per_period() {
            return Err(Error::InvalidSlots);
        }
        let packed = self.bytes[10 + usize::from(slot) / 2];
        Ok(if slot % 2 == 0 {
            packed >> 4
        } else {
            packed & 15
        })
    }
    /// Scan the bounded state table in flash. Only the current call's typed
    /// arguments are decoded into temporary RAM, never a complete command chain.
    pub fn calls<'r, C: ?Sized>(
        self,
        state: u8,
        phase: Phase,
        registry: &'r Registry<'r, C>,
    ) -> Result<ViewCalls<'a, 'r, C>> {
        let mut cursor = Binary::new(&self.bytes[self.states_offset() + 1..self.bytes.len() - 4]);
        for _ in 0..self.state_count() {
            let id = cursor.byte()?;
            for current in [Phase::Entry, Phase::Exit] {
                let count = cursor.byte()?;
                if id == state && current == phase {
                    return Ok(ViewCalls {
                        cursor,
                        remaining: count,
                        registry,
                    });
                }
                for _ in 0..count {
                    decode_call(&mut cursor, registry)?;
                }
            }
        }
        Err(Error::MissingState)
    }
}

pub struct ViewCalls<'a, 'r, C: ?Sized> {
    cursor: Binary<'a>,
    remaining: u8,
    registry: &'r Registry<'r, C>,
}
impl<C: ?Sized> Iterator for ViewCalls<'_, '_, C> {
    type Item = Result<Call>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        let result = decode_call(&mut self.cursor, self.registry);
        if result.is_err() {
            self.remaining = 0;
        }
        Some(result)
    }
}
