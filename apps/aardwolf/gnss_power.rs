//! Volatile L4 PSMCT profiles. Navigation drops to 0.1 Hz after fix; TP5/CFG-TP is
//! configured independently by gnss_time and is never disabled here.
//! M7/M8: UBX-CFG-PM2 v1 + CFG-RXM. M10: CFG-PM via VALSET/VALGET.
use crate::config::GPS_CYCLIC_NAV_PERIOD_MS;
use crate::gnss_profile::Receiver;
use raylar_drivers::gps::ublox::{self, Pvt};

pub const LEGACY_FULL: [u8; 10] = ublox::packet(6, 0x11, &[8, 0]);
pub const LEGACY_CYCLIC: [u8; 10] = ublox::packet(6, 0x11, &[8, 1]);
pub const LEGACY_RXM_POLL: [u8; 8] = ublox::packet(6, 0x11, &[]);
pub const LEGACY_RATE: [u8; 14] = ublox::packet(6, 8, &[0xe8, 3, 1, 0, 1, 0]);
pub const LEGACY_CYCLIC_RATE: [u8; 14] = {
    let period = GPS_CYCLIC_NAV_PERIOD_MS.to_le_bytes();
    ublox::packet(6, 8, &[period[0], period[1], 1, 0, 1, 0])
};
pub const LEGACY_RATE_POLL: [u8; 8] = ublox::packet(6, 8, &[]);
pub const LEGACY_PM_POLL: [u8; 8] = ublox::packet(6, 0x3b, &[]);
// mode=01 (cyclic), doNotEnterOff, updateEPH, updateRTC. No EXTINT control.
const PM_FLAGS: u32 = (1 << 17) | (1 << 16) | (1 << 12) | (1 << 11);
// Exclude reserved bits (some legacy ROMs report bit 15 set).
const PM_FLAGS_MASK: u32 = (3 << 17) | (1 << 16) | 0x1ff0;
pub const LEGACY_PM: [u8; 52] = {
    let mut p = [0; 44];
    p[0] = 1;
    let flags = PM_FLAGS.to_le_bytes();
    let update = (GPS_CYCLIC_NAV_PERIOD_MS as u32).to_le_bytes();
    let search = 10_000u32.to_le_bytes();
    let mut i = 0;
    while i < 4 {
        p[4 + i] = flags[i];
        p[8 + i] = update[i];
        p[12 + i] = search[i];
        i += 1;
    }
    ublox::packet(6, 0x3b, &p)
};

const M10_KEYS: [(u32, u32); 9] = [
    (0x20d00001, 0),    // CFG-PM-OPERATEMODE: FULL until a position fix
    (0x30210001, 1000), // CFG-RATE-MEAS: ms
    (0x30210002, 1),    // CFG-RATE-NAV: one measurement per solution
    (0x20210003, 1),    // CFG-RATE-TIMEREF: GPS
    (0x10d00008, 1),    // CFG-PM-DONOTENTEROFF: reacquire instead of backup
    (0x10d0000a, 1),    // CFG-PM-UPDATEEPH
    (0x10d0000c, 0),    // CFG-PM-EXTINTWAKE
    (0x10d0000d, 0),    // CFG-PM-EXTINTBACKUP
    (0x10d0000e, 0),    // CFG-PM-EXTINTINACTIVE
];

pub const M10_FULL: [u8; 59] = m10_set(false);
pub const M10_CYCLIC: [u8; 59] = m10_set(true);
pub const M10_POLL: [u8; 48] = m10_poll();

const fn m10_value(i: usize, cyclic: bool) -> u32 {
    match (i, cyclic) {
        (0, true) => 2, // PSMCT
        (1, true) => GPS_CYCLIC_NAV_PERIOD_MS as u32,
        _ => M10_KEYS[i].1,
    }
}

pub const fn m10_set(cyclic: bool) -> [u8; 59] {
    let mut p = [0; 51];
    p[1] = 1; // RAM only: never persist receiver power policy to BBR/flash.
    let mut at = 4;
    let mut i = 0;
    while i < M10_KEYS.len() {
        let (key, _) = M10_KEYS[i];
        let key_bytes = key.to_le_bytes();
        let mut b = 0;
        while b < 4 {
            p[at + b] = key_bytes[b];
            b += 1;
        }
        at += 4;
        let n = width(key);
        let value = m10_value(i, cyclic);
        let value_bytes = value.to_le_bytes();
        b = 0;
        while b < n {
            p[at + b] = value_bytes[b];
            b += 1;
        }
        at += n;
        i += 1;
    }
    assert!(at == p.len());
    ublox::packet(6, 0x8a, &p)
}

pub const fn m10_poll() -> [u8; 48] {
    let mut p = [0; 40]; // VALGET RAM, all profile keys.
    let mut i = 0;
    while i < M10_KEYS.len() {
        let bytes = M10_KEYS[i].0.to_le_bytes();
        let mut b = 0;
        while b < 4 {
            p[4 + i * 4 + b] = bytes[b];
            b += 1;
        }
        i += 1;
    }
    ublox::packet(6, 0x8b, &p)
}

const fn width(key: u32) -> usize {
    if key >> 28 == 3 {
        2
    } else {
        1
    }
}

fn m10_matches(p: &[u8], cyclic: bool) -> bool {
    if p.len() != 51 || p[..4] != [1, 0, 0, 0] {
        return false;
    }
    let (mut at, mut seen) = (4, 0u16);
    while at + 4 <= p.len() {
        let key = u32::from_le_bytes(p[at..at + 4].try_into().unwrap());
        at += 4;
        let Some(i) = M10_KEYS.iter().position(|(k, _)| *k == key) else {
            return false;
        };
        let n = width(key);
        let value = m10_value(i, cyclic);
        if seen & (1 << i) != 0 || p.get(at..at + n) != Some(&value.to_le_bytes()[..n]) {
            return false;
        }
        seen |= 1 << i;
        at += n;
    }
    at == p.len() && seen == 0x1ff
}

/// Accumulate readback evidence; ACK alone is insufficient. Legacy receivers
/// require independent rate, power-management and RXM responses.
pub fn evidence(receiver: Receiver, cyclic: bool, class: u8, id: u8, p: &[u8]) -> u8 {
    if class != 6 {
        return 0;
    }
    if receiver == Receiver::M10 {
        return if id == 0x8b && m10_matches(p, cyclic) {
            7
        } else {
            0
        };
    }
    match id {
        8 if p
            == &if cyclic {
                LEGACY_CYCLIC_RATE
            } else {
                LEGACY_RATE
            }[6..12] =>
        {
            1
        }
        0x11 if p.len() == 2
            && if cyclic {
                p[1] == 1
            } else {
                matches!(p[1], 0 | 4)
            } =>
        {
            2
        }
        0x3b if matches!(p.len(), 44 | 48)
            && matches!(p[0], 1 | 2)
            && u32::from_le_bytes(p[4..8].try_into().unwrap()) & PM_FLAGS_MASK == PM_FLAGS
            && p[8..24] == LEGACY_PM[14..30] =>
        {
            4
        }
        _ => 0,
    }
}

/// Position validity is independent of native UTC resolution and clock lock.
pub fn valid_position(p: &Pvt) -> bool {
    matches!(p.fix_type, 2 | 3)
        && p.flags & 1 != 0
        && !p.invalid_llh
        && (-900_000_000..=900_000_000).contains(&p.latitude_e7)
        && (-1_800_000_000..=1_800_000_000).contains(&p.longitude_e7)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_specific_readback_requires_rate_and_power_mode() {
        for receiver in [Receiver::M7, Receiver::M8] {
            assert_eq!(evidence(receiver, false, 6, 0x11, &[8, 4]), 2);
            let mut reserved = LEGACY_PM;
            reserved[13] |= 0x80; // Reserved PM2 flags bit 15.
            assert_eq!(evidence(receiver, true, 6, 0x3b, &reserved[6..50]), 4);
            reserved[14] ^= 1; // A changed update period is significant.
            assert_eq!(evidence(receiver, true, 6, 0x3b, &reserved[6..50]), 0);
            for cyclic in [false, true] {
                let rxm = if cyclic { LEGACY_CYCLIC } else { LEGACY_FULL };
                let rate = if cyclic {
                    LEGACY_CYCLIC_RATE
                } else {
                    LEGACY_RATE
                };
                assert_eq!(evidence(receiver, cyclic, 6, 8, &rate[6..12]), 1);
                assert_eq!(evidence(receiver, !cyclic, 6, 8, &rate[6..12]), 0);
                assert_eq!(evidence(receiver, cyclic, 6, 0x11, &rxm[6..8]), 2);
                assert_eq!(evidence(receiver, cyclic, 6, 0x3b, &LEGACY_PM[6..50]), 4);
                assert_eq!(evidence(receiver, !cyclic, 6, 0x11, &rxm[6..8]), 0);
            }
        }
        for cyclic in [false, true] {
            let mut reply = m10_set(cyclic);
            reply[6..10].copy_from_slice(&[1, 0, 0, 0]);
            assert_eq!(evidence(Receiver::M10, cyclic, 6, 0x8b, &reply[6..57]), 7);
            assert_eq!(evidence(Receiver::M10, !cyclic, 6, 0x8b, &reply[6..57]), 0);
            // Wrong layer, rate, missing/duplicate keys must not report success.
            for offset in [7, 20, 26] {
                let mut bad = reply;
                bad[offset] ^= 1;
                assert_eq!(evidence(Receiver::M10, cyclic, 6, 0x8b, &bad[6..57]), 0);
            }
            reply[15..19].copy_from_slice(&0x20d00001u32.to_le_bytes());
            assert!(!m10_matches(&reply[6..57], cyclic));
        }
    }

    #[test]
    fn commands_are_checksum_valid_and_never_change_timepulse_or_persist() {
        for packet in [
            LEGACY_FULL.as_slice(),
            LEGACY_CYCLIC.as_slice(),
            &LEGACY_RATE,
            &LEGACY_CYCLIC_RATE,
            &LEGACY_PM,
            &m10_set(false),
            &m10_set(true),
            &m10_poll(),
        ] {
            let end = packet.len() - 2;
            assert_eq!(
                ublox::ubx_checksum(&packet[2..end]),
                (packet[end], packet[end + 1])
            );
            assert_eq!(packet[2], 6);
            assert!(!matches!(packet[3], 0x31 | 9)); // TP5 / CFG-CFG
        }
        assert_eq!(m10_set(true)[7], 1); // RAM only
        assert_eq!(&LEGACY_RATE[6..12], &[0xe8, 3, 1, 0, 1, 0]);
        assert_eq!(&LEGACY_CYCLIC_RATE[6..12], &[0x10, 0x27, 1, 0, 1, 0]);
        assert_eq!(&LEGACY_PM[14..18], &10_000u32.to_le_bytes());
        // Decode the actual wire fields independently of the readback helper.
        assert_eq!(&M10_FULL[19..21], &1000u16.to_le_bytes());
        assert_eq!(&M10_CYCLIC[19..21], &10_000u16.to_le_bytes());
        assert_eq!(PM_FLAGS & (3 << 17), 1 << 17); // PSMCT, never PSMOO
        assert_ne!(PM_FLAGS & (1 << 16), 0); // no inactive fallback after fix loss
    }

    #[test]
    fn cyclic_entry_needs_a_real_position_but_not_utc_or_calibration() {
        let mut payload = [0; 92];
        payload[20] = 3;
        payload[21] = 1;
        let p = Receiver::M8.nav_pvt(&payload).unwrap();
        assert!(!p.qualified()); // Native UTC is unresolved.
        assert!(valid_position(&p));
        for fix in [0, 1, 4, 5] {
            payload[20] = fix;
            assert!(!valid_position(&Receiver::M8.nav_pvt(&payload).unwrap()));
        }
        payload[20] = 2;
        payload[21] = 0;
        assert!(!valid_position(&Receiver::M8.nav_pvt(&payload).unwrap()));
        payload[21] = 1;
        payload[78] = 1;
        assert!(!valid_position(&Receiver::M10.nav_pvt(&payload).unwrap()));
        payload[78] = 0;
        payload[28..32].copy_from_slice(&900_000_001i32.to_le_bytes());
        assert!(!valid_position(&Receiver::M8.nav_pvt(&payload).unwrap()));
    }
}
