//! Two erase-independent slots. Body and CRC are verified before a separate
//! final write commits the record. The previous slot is never erased first.
use crate::{
    snapshot::{property, validate_value},
    Setting, Snapshot,
};
use heapless::Vec;
use raylar_rpc_service::{Registry, Type, Value};

pub const RECORD_BYTES: usize = 1024;
const HEADER: usize = 32;
const COMMIT: usize = RECORD_BYTES - 16;
pub const PAYLOAD_BYTES: usize = COMMIT - HEADER;
const MAGIC: &[u8; 8] = b"CRLCFG01";
const COMMITTED: &[u8; 16] = b"CaracalCommitted";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Io,
    Verify,
    Capacity,
    Incompatible,
    GenerationExhausted,
}

pub trait FlashStorage {
    /// Slot accesses are relative to one of two independent erase units.
    fn read(&mut self, slot: usize, offset: usize, output: &mut [u8]) -> Result<(), Error>;
    fn erase(&mut self, slot: usize) -> Result<(), Error>;
    /// Journal writes are aligned multiples of 16 bytes.
    fn write(&mut self, slot: usize, offset: usize, input: &[u8]) -> Result<(), Error>;
}

/// Memory-mapped flash tied to the storage owner's borrow. Implementations must
/// expose the same bytes as read(), and mutation requires exclusive ownership.
pub trait MappedFlashStorage: FlashStorage {
    fn mapped_slot(&self, slot: usize) -> Result<&[u8], Error>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordLocation {
    pub generation: u64,
    slot: usize,
}

#[derive(Clone, Debug)]
pub struct Record {
    pub generation: u64,
    pub payload: Vec<u8, PAYLOAD_BYTES>,
    slot: usize,
}
impl Record {
    pub fn location(&self) -> RecordLocation {
        RecordLocation {
            generation: self.generation,
            slot: self.slot,
        }
    }
}

/// Owns the flash peripheral after startup transactions have finished. It has
/// no erase/write API. Views borrow this owner, so its journal cannot be reused
/// to overwrite an executing schedule, including the inactive erase slot.
///
/// ```compile_fail
/// use raylar_config_service::persistence::{FrozenJournal, MappedFlashStorage};
/// fn cannot_rewrite_active_flash<F: MappedFlashStorage>(mut journal: FrozenJournal<F>) {
///     journal.persist(b"replacement").unwrap();
/// }
/// ```
pub struct FrozenJournal<F> {
    flash: F,
    selected: Option<RecordLocation>,
}
impl<F: MappedFlashStorage> FrozenJournal<F> {
    pub fn payload(&self) -> Result<Option<&[u8]>, Error> {
        let Some(selected) = self.selected else {
            return Ok(None);
        };
        let bytes = self
            .flash
            .mapped_slot(selected.slot)?
            .get(..RECORD_BYTES)
            .ok_or(Error::Capacity)?;
        if &bytes[..8] != MAGIC
            || bytes[8..10] != 1u16.to_le_bytes()
            || &bytes[COMMIT..] != COMMITTED
            || u64::from_le_bytes(bytes[12..20].try_into().unwrap()) != selected.generation
            || record_crc(&bytes[..COMMIT]) != u32::from_le_bytes(bytes[20..24].try_into().unwrap())
        {
            return Err(Error::Verify);
        }
        let length = usize::from(u16::from_le_bytes(bytes[10..12].try_into().unwrap()));
        if length > PAYLOAD_BYTES {
            return Err(Error::Capacity);
        }
        Ok(Some(&bytes[HEADER..HEADER + length]))
    }
    pub fn schedule<C: ?Sized>(
        &self,
        registry: &Registry<'_, C>,
    ) -> Result<Option<raylar_scheduler_service::ScheduleView<'_>>, Error> {
        self.payload()?
            .map(|bytes| Snapshot::view_schedule(bytes, registry))
            .transpose()
            .map(Option::flatten)
    }
}

pub struct Journal<F> {
    flash: F,
}

impl<F: FlashStorage> Journal<F> {
    pub fn new(flash: F) -> Self {
        Self { flash }
    }
    pub fn into_inner(self) -> F {
        self.flash
    }
    pub fn storage_mut(&mut self) -> &mut F {
        &mut self.flash
    }
    pub fn freeze(self, selected: Option<RecordLocation>) -> FrozenJournal<F> {
        FrozenJournal {
            flash: self.flash,
            selected,
        }
    }

    pub fn read_slot(&mut self, slot: usize) -> Result<Option<Record>, Error> {
        let mut bytes = [0; RECORD_BYTES];
        self.flash.read(slot, 0, &mut bytes)?;
        if &bytes[..8] != MAGIC
            || bytes[8..10] != 1u16.to_le_bytes()
            || &bytes[COMMIT..] != COMMITTED
        {
            return Ok(None);
        }
        let length = u16::from_le_bytes(bytes[10..12].try_into().unwrap()) as usize;
        let expected = u32::from_le_bytes(bytes[20..24].try_into().unwrap());
        if length > PAYLOAD_BYTES || record_crc(&bytes[..COMMIT]) != expected {
            return Ok(None);
        }
        let generation = u64::from_le_bytes(bytes[12..20].try_into().unwrap());
        if generation == 0 {
            return Ok(None);
        }
        Ok(Some(Record {
            slot,
            generation,
            payload: Vec::from_slice(&bytes[HEADER..HEADER + length])
                .map_err(|_| Error::Capacity)?,
        }))
    }

    pub fn latest(&mut self) -> Result<Option<Record>, Error> {
        // A media read error is not an erased slot. Never overwrite an unknown
        // previous generation on the assumption that a failed read was empty.
        // Avoid constructing/moving a tuple of two full payloads on the stack.
        let mut latest = self.read_slot(0)?;
        if let Some(next) = self.read_slot(1)? {
            if latest
                .as_ref()
                .is_none_or(|old| next.generation > old.generation)
            {
                latest = Some(next);
            }
        }
        Ok(latest)
    }

    pub fn persist(&mut self, payload: &[u8]) -> Result<(u64, bool), Error> {
        self.persist_record(payload)
            .map(|(record, changed)| (record.generation, changed))
    }

    pub fn persist_record(&mut self, payload: &[u8]) -> Result<(RecordLocation, bool), Error> {
        if payload.len() > PAYLOAD_BYTES {
            return Err(Error::Capacity);
        }
        let previous = self.latest()?;
        if let Some(record) = &previous {
            if record.payload.as_slice() == payload {
                return Ok((record.location(), false));
            }
        }
        let generation = previous.as_ref().map_or(Ok(1), |record| {
            record
                .generation
                .checked_add(1)
                .ok_or(Error::GenerationExhausted)
        })?;
        let slot = previous.as_ref().map_or(0, |record| 1 - record.slot);
        let mut bytes = [0xff; RECORD_BYTES];
        bytes[..8].copy_from_slice(MAGIC);
        bytes[8..10].copy_from_slice(&1u16.to_le_bytes());
        bytes[10..12].copy_from_slice(&(payload.len() as u16).to_le_bytes());
        bytes[12..20].copy_from_slice(&generation.to_le_bytes());
        bytes[HEADER..HEADER + payload.len()].copy_from_slice(payload);
        let checksum = record_crc(&bytes[..COMMIT]);
        bytes[20..24].copy_from_slice(&checksum.to_le_bytes());
        self.flash.erase(slot)?;
        self.flash.write(slot, 0, &bytes[..COMMIT])?;
        let mut readback = [0; RECORD_BYTES];
        self.flash.read(slot, 0, &mut readback[..COMMIT])?;
        if readback[..COMMIT] != bytes[..COMMIT] {
            return Err(Error::Verify);
        }
        self.flash.write(slot, COMMIT, COMMITTED)?;
        let committed = self.read_slot(slot)?.ok_or(Error::Verify)?;
        if committed.generation != generation || committed.payload.as_slice() != payload {
            return Err(Error::Verify);
        }
        Ok((committed.location(), true))
    }
}

fn record_crc(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for (index, &byte) in bytes.iter().enumerate() {
        crc ^= u32::from(if (20..24).contains(&index) { 0 } else { byte });
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320 & (0u32.wrapping_sub(crc & 1)));
        }
    }
    !crc
}

impl Snapshot {
    pub fn encode(&self) -> Result<Vec<u8, PAYLOAD_BYTES>, Error> {
        let mut bytes = Vec::new();
        bytes
            .push(self.settings().len() as u8)
            .map_err(|_| Error::Capacity)?;
        for setting in self.settings() {
            put_text(&mut bytes, setting.property)?;
            let (tag, value): (u8, &[u8]) = match &setting.value {
                Value::Bool(value) => {
                    bytes.push(1).map_err(|_| Error::Capacity)?;
                    bytes.push(u8::from(*value)).map_err(|_| Error::Capacity)?;
                    continue;
                }
                Value::U8(value) => (2, core::slice::from_ref(value)),
                Value::U32(value) => {
                    bytes.push(3).map_err(|_| Error::Capacity)?;
                    bytes
                        .extend_from_slice(&value.to_le_bytes())
                        .map_err(|_| Error::Capacity)?;
                    continue;
                }
                Value::U64(value) => {
                    bytes.push(4).map_err(|_| Error::Capacity)?;
                    bytes
                        .extend_from_slice(&value.to_le_bytes())
                        .map_err(|_| Error::Capacity)?;
                    continue;
                }
                Value::Enum { kind, value } => {
                    bytes.push(5).map_err(|_| Error::Capacity)?;
                    put_text(&mut bytes, kind)?;
                    bytes
                        .extend_from_slice(&value.to_le_bytes())
                        .map_err(|_| Error::Capacity)?;
                    continue;
                }
                _ => return Err(Error::Incompatible),
            };
            bytes.push(tag).map_err(|_| Error::Capacity)?;
            bytes
                .extend_from_slice(value)
                .map_err(|_| Error::Capacity)?;
        }
        if let Some(schedule) = self.schedule() {
            let schedule = schedule.encode().map_err(|_| Error::Incompatible)?;
            bytes
                .extend_from_slice(b"SCH1")
                .map_err(|_| Error::Capacity)?;
            bytes
                .extend_from_slice(&(schedule.len() as u16).to_le_bytes())
                .map_err(|_| Error::Capacity)?;
            bytes
                .extend_from_slice(&schedule)
                .map_err(|_| Error::Capacity)?;
        }
        Ok(bytes)
    }

    // Recovery reads journal records before decoding. Keep decoder scratch out
    // of the caller's record-selection frame on MCUs with small stacks.
    #[inline(never)]
    pub fn decode<C: ?Sized>(bytes: &[u8], registry: &Registry<'_, C>) -> Result<Self, Error> {
        let (mut snapshot, schedule) = Self::decode_parts(bytes, registry)?;
        if let Some(bytes) = schedule {
            snapshot.schedule = Some(
                raylar_scheduler_service::Schedule::decode(bytes, registry)
                    .map_err(|_| Error::Incompatible)?,
            );
        }
        Ok(snapshot)
    }

    pub fn view_schedule<'a, C: ?Sized>(
        bytes: &'a [u8],
        registry: &Registry<'_, C>,
    ) -> Result<Option<raylar_scheduler_service::ScheduleView<'a>>, Error> {
        let (_, schedule) = Self::decode_parts(bytes, registry)?;
        schedule
            .map(|bytes| {
                raylar_scheduler_service::ScheduleView::new(bytes, registry)
                    .map_err(|_| Error::Incompatible)
            })
            .transpose()
    }

    fn decode_parts<'a, C: ?Sized>(
        bytes: &'a [u8],
        registry: &Registry<'_, C>,
    ) -> Result<(Self, Option<&'a [u8]>), Error> {
        let mut cursor = Binary { bytes, position: 0 };
        let count = cursor.take(1)?[0] as usize;
        let mut snapshot = Self::default();
        for _ in 0..count {
            let command = property(registry, cursor.text()?).ok_or(Error::Incompatible)?;
            let value = match cursor.take(1)?[0] {
                1 => match cursor.take(1)?[0] {
                    0 => Value::Bool(false),
                    1 => Value::Bool(true),
                    _ => return Err(Error::Incompatible),
                },
                2 => Value::U8(cursor.take(1)?[0]),
                3 => Value::U32(u32::from_le_bytes(cursor.take(4)?.try_into().unwrap())),
                4 => Value::U64(u64::from_le_bytes(cursor.take(8)?.try_into().unwrap())),
                5 => {
                    let kind = cursor.text()?;
                    let [Type::Enum(expected)] = command.arguments else {
                        return Err(Error::Incompatible);
                    };
                    if kind != *expected {
                        return Err(Error::Incompatible);
                    }
                    Value::Enum {
                        kind: expected,
                        value: u32::from_le_bytes(cursor.take(4)?.try_into().unwrap()),
                    }
                }
                _ => return Err(Error::Incompatible),
            };
            validate_value(command, value).map_err(|_| Error::Incompatible)?;
            snapshot
                .assign(
                    Setting::new(command.configuration.unwrap().property, value),
                    false,
                )
                .map_err(|_| Error::Incompatible)?;
        }
        // The optional extension preserves existing schedule-free snapshots.
        let mut schedule = None;
        if cursor.position != bytes.len() {
            if cursor.take(4)? != b"SCH1" {
                return Err(Error::Incompatible);
            }
            let length = u16::from_le_bytes(cursor.take(2)?.try_into().unwrap()) as usize;
            schedule = Some(cursor.take(length)?);
        }
        if cursor.position != bytes.len() {
            return Err(Error::Incompatible);
        }
        snapshot.plan(registry).map_err(|_| Error::Incompatible)?;
        Ok((snapshot, schedule))
    }
}

fn put_text(bytes: &mut Vec<u8, PAYLOAD_BYTES>, text: &str) -> Result<(), Error> {
    let length = u8::try_from(text.len()).map_err(|_| Error::Capacity)?;
    bytes.push(length).map_err(|_| Error::Capacity)?;
    bytes
        .extend_from_slice(text.as_bytes())
        .map_err(|_| Error::Capacity)
}

struct Binary<'a> {
    bytes: &'a [u8],
    position: usize,
}
impl<'a> Binary<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], Error> {
        let end = self
            .position
            .checked_add(count)
            .ok_or(Error::Incompatible)?;
        let result = self
            .bytes
            .get(self.position..end)
            .ok_or(Error::Incompatible)?;
        self.position = end;
        Ok(result)
    }
    fn text(&mut self) -> Result<&'a str, Error> {
        let length = self.take(1)?[0] as usize;
        core::str::from_utf8(self.take(length)?).map_err(|_| Error::Incompatible)
    }
}
