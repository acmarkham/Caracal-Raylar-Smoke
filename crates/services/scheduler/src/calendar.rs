use crate::{Error, Result, MAX_SLOTS};
use raylar_time_service::UtcTimestamp;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Repeat {
    Hourly = 0,
    Daily = 1,
    Weekly = 2,
    Monthly = 3,
    Yearly = 4,
}

impl Repeat {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "hourly" => Some(Self::Hourly),
            "daily" => Some(Self::Daily),
            "weekly" => Some(Self::Weekly),
            "monthly" => Some(Self::Monthly),
            "yearly" => Some(Self::Yearly),
            _ => None,
        }
    }
    pub(crate) fn decode(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::Hourly),
            1 => Ok(Self::Daily),
            2 => Ok(Self::Weekly),
            3 => Ok(Self::Monthly),
            4 => Ok(Self::Yearly),
            _ => Err(Error::Corrupt),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub period_start: UtcTimestamp,
    pub period_end: UtcTimestamp,
    pub slot: u16,
    pub next_boundary: UtcTimestamp,
}

/// POSIX UTC, with microsecond half-open slots. Leap seconds follow the Time
/// Service representation. Calendar arithmetic supports years 1 through 9998.
pub fn position(repeat: Repeat, slots: u16, now: UtcTimestamp) -> Result<Position> {
    if slots == 0 || usize::from(slots) > MAX_SLOTS {
        return Err(Error::InvalidSlots);
    }
    if now.microseconds >= 1_000_000 {
        return Err(Error::InvalidTime);
    }
    let day = now.seconds.div_euclid(86_400);
    // Civil date conversion, using March-based Gregorian eras (400 years).
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    if !(1..=9998).contains(&year) {
        return Err(Error::InvalidTime);
    }
    let (start, end) = match repeat {
        Repeat::Hourly => {
            let start = now.seconds.div_euclid(3600) * 3600;
            (start, start + 3600)
        }
        Repeat::Daily => (day * 86_400, (day + 1) * 86_400),
        Repeat::Weekly => {
            // 1970-01-01 was Thursday; Monday is weekday zero.
            let start = (day - (day + 3).rem_euclid(7)) * 86_400;
            (start, start + 7 * 86_400)
        }
        Repeat::Monthly => (
            days(year, month) * 86_400,
            days(
                year + i64::from(month == 12),
                if month == 12 { 1 } else { month + 1 },
            ) * 86_400,
        ),
        Repeat::Yearly => (days(year, 1) * 86_400, days(year + 1, 1) * 86_400),
    };
    let duration = i128::from(end - start) * 1_000_000;
    let elapsed = i128::from(now.seconds - start) * 1_000_000 + i128::from(now.microseconds);
    let slot = (elapsed * i128::from(slots) / duration) as u16;
    // Ceiling division is essential when a period does not divide exactly.
    let offset = ((i128::from(slot) + 1) * duration + i128::from(slots) - 1) / i128::from(slots);
    Ok(Position {
        period_start: UtcTimestamp {
            seconds: start,
            microseconds: 0,
        },
        period_end: UtcTimestamp {
            seconds: end,
            microseconds: 0,
        },
        slot,
        next_boundary: UtcTimestamp {
            seconds: start + (offset / 1_000_000) as i64,
            microseconds: (offset % 1_000_000) as u32,
        },
    })
}

fn days(mut year: i64, month: i64) -> i64 {
    year -= i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + (153 * mp + 2) / 5 - 719_468
}
