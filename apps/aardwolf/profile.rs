//! Physical capabilities and bounded workspaces. Behavior belongs in settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Profile {
    pub name: &'static str,
    pub channels: u8,
    pub flac_block: usize,
    pub crcl_block: usize,
    pub radio: bool,
    pub inertial_sensors: bool,
    pub battery: bool,
    pub button: bool,
    pub gnss_autodetect: bool,
}
pub const U5: Profile = Profile {
    name: "U5",
    channels: 6,
    flac_block: 2048,
    crcl_block: 1024,
    radio: true,
    inertial_sensors: true,
    battery: true,
    button: true,
    gnss_autodetect: false,
};
pub const L4: Profile = Profile {
    name: "L4Evo",
    channels: 4,
    flac_block: 256,
    crcl_block: 256,
    radio: false,
    inertial_sensors: false,
    battery: false,
    button: false,
    gnss_autodetect: true,
};
pub const ACTIVE: Profile = if cfg!(feature = "profile-l4") { L4 } else { U5 };

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn board_differences_are_capabilities_and_workspaces() {
        assert_eq!((U5.channels, L4.channels), (6, 4));
        assert!(U5.radio && U5.inertial_sensors && U5.battery && U5.button);
        assert!(!L4.radio && !L4.inertial_sensors && !L4.battery && !L4.button);
        assert!(L4.gnss_autodetect);
        assert!(L4.crcl_block < U5.crcl_block);
    }
}
