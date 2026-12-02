//! Schedule parsing belongs to Configuration, never the runtime scheduler.
use crate::{json::Cursor, Error, Result};
use heapless::Vec;
use raylar_rpc_service::{Call, Registry};
use raylar_scheduler_service::{Repeat, Schedule, MAX_CHAIN_COMMANDS, MAX_SLOTS};

pub(crate) fn parse<C: ?Sized>(
    cursor: &mut Cursor<'_>,
    registry: &Registry<'_, C>,
) -> Result<Schedule> {
    let mut schedule = Schedule::new(0, false, Repeat::Hourly, 0);
    let mut slots = Vec::<u8, MAX_SLOTS>::new();
    let mut seen = 0u16;
    let mut checksum = None;
    cursor.expect(b'{')?;
    if !cursor.take(b'}') {
        loop {
            let key = cursor.string()?;
            let field = match key.as_str() {
                "enabled" => 0,
                "repeat" => 1,
                "slots_per_period" => 2,
                "states" => 3,
                "slots" => 4,
                "version" | "revision" => 5,
                "format_version" => 6,
                "checksum_crc32" => 7,
                _ => {
                    return Err(Error::UnknownField {
                        offset: cursor.position,
                    })
                }
            };
            if seen & (1 << field) != 0 {
                return Err(Error::Duplicate("schedule field"));
            }
            seen |= 1 << field;
            cursor.expect(b':')?;
            match field {
                0 => {
                    // Reuse JSON token boundaries enforced by the surrounding object.
                    while cursor
                        .bytes
                        .get(cursor.position)
                        .is_some_and(u8::is_ascii_whitespace)
                    {
                        cursor.position += 1;
                    }
                    if cursor.bytes[cursor.position..].starts_with(b"true") {
                        schedule.enabled = true;
                        cursor.position += 4;
                    } else if cursor.bytes[cursor.position..].starts_with(b"false") {
                        schedule.enabled = false;
                        cursor.position += 5;
                    } else {
                        return Err(cursor.error());
                    }
                }
                1 => {
                    schedule.repeat = Repeat::parse(cursor.string()?.as_str())
                        .ok_or(Error::InvalidValue("schedule.repeat"))?
                }
                2 => {
                    schedule.slots_per_period = cursor
                        .integer()?
                        .try_into()
                        .map_err(|_| Error::InvalidValue("schedule.slots_per_period"))?
                }
                3 => states(cursor, &mut schedule, registry)?,
                4 => {
                    cursor.expect(b'[')?;
                    if !cursor.take(b']') {
                        loop {
                            let state = cursor
                                .integer()?
                                .try_into()
                                .map_err(|_| Error::InvalidValue("schedule.slots"))?;
                            slots.push(state).map_err(|_| Error::Capacity)?;
                            if cursor.take(b']') {
                                break;
                            }
                            cursor.expect(b',')?;
                        }
                    }
                }
                5 => {
                    schedule.revision = cursor
                        .integer()?
                        .try_into()
                        .map_err(|_| Error::InvalidValue("schedule.revision"))?
                }
                6 => {
                    schedule.format_version = cursor
                        .integer()?
                        .try_into()
                        .map_err(|_| Error::InvalidValue("schedule.format_version"))?
                }
                7 => {
                    // Accept the log-friendly hexadecimal spelling as well as a JSON integer.
                    if cursor.take(b'"') {
                        cursor.position -= 1;
                        let text = cursor.string()?;
                        checksum = Some(if let Some(hex) = text.strip_prefix("0x") {
                            u32::from_str_radix(hex, 16)
                                .map_err(|_| Error::InvalidValue("schedule.checksum_crc32"))?
                        } else {
                            text.parse()
                                .map_err(|_| Error::InvalidValue("schedule.checksum_crc32"))?
                        });
                    } else {
                        checksum = Some(
                            cursor
                                .integer()?
                                .try_into()
                                .map_err(|_| Error::InvalidValue("schedule.checksum_crc32"))?,
                        );
                    }
                }
                _ => unreachable!(),
            }
            if cursor.take(b'}') {
                break;
            }
            cursor.expect(b',')?;
        }
    }
    if seen & 1 == 0 {
        return Err(Error::Missing("schedule.enabled"));
    }
    if schedule.enabled && seen & 31 != 31 {
        return Err(Error::Missing(
            "schedule repeat, slots_per_period, states or slots",
        ));
    }
    schedule.set_slots(&slots)?;
    schedule.validate(registry)?;
    if checksum.is_some_and(|expected| schedule.checksum() != Ok(expected)) {
        return Err(raylar_scheduler_service::Error::Checksum.into());
    }
    Ok(schedule)
}

fn states<C: ?Sized>(
    cursor: &mut Cursor<'_>,
    schedule: &mut Schedule,
    registry: &Registry<'_, C>,
) -> Result<()> {
    cursor.expect(b'{')?;
    if cursor.take(b'}') {
        return Ok(());
    }
    loop {
        let key = cursor.string()?;
        let id = if let Some(hex) = key.strip_prefix("0x") {
            u8::from_str_radix(hex, 16)
        } else {
            key.parse::<u8>()
        }
        .map_err(|_| Error::InvalidValue("schedule.states"))?;
        cursor.expect(b':')?;
        cursor.expect(b'{')?;
        let mut entry = Vec::<Call, MAX_CHAIN_COMMANDS>::new();
        let mut exit = Vec::<Call, MAX_CHAIN_COMMANDS>::new();
        let mut seen = 0u8;
        if !cursor.take(b'}') {
            loop {
                let key = cursor.string()?;
                let field = match key.as_str() {
                    "entry_rpc" => 1,
                    "exit_rpc" => 2,
                    _ => {
                        return Err(Error::UnknownField {
                            offset: cursor.position,
                        })
                    }
                };
                if seen & field != 0 {
                    return Err(Error::Duplicate("schedule RPC chain"));
                }
                seen |= field;
                cursor.expect(b':')?;
                let chain = if field == 1 { &mut entry } else { &mut exit };
                cursor.expect(b'[')?;
                if !cursor.take(b']') {
                    loop {
                        let expression = cursor.string()?;
                        let call = registry
                            .parse(expression.as_str())
                            .map_err(|error| Error::Schedule(error.into()))?;
                        chain.push(call).map_err(|_| Error::Capacity)?;
                        if cursor.take(b']') {
                            break;
                        }
                        cursor.expect(b',')?;
                    }
                }
                if cursor.take(b'}') {
                    break;
                }
                cursor.expect(b',')?;
            }
        }
        schedule.define_state(id, &entry, &exit)?;
        if cursor.take(b'}') {
            return Ok(());
        }
        cursor.expect(b',')?;
    }
}
