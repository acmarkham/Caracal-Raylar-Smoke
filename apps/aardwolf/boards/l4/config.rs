#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpsSleepMode {
    HW,
    CYCLIC,
}

/// Compile-time L4 GPS policy. Select CYCLIC with the `gps-cyclic` feature.
pub const GPS_SLEEP_MODE: GpsSleepMode = if cfg!(feature = "gps-cyclic") {
    GpsSleepMode::CYCLIC
} else {
    GpsSleepMode::HW
};

/// Navigation period after CYCLIC entry; acquisition and PPS remain at 1 Hz.
pub const GPS_CYCLIC_NAV_PERIOD_MS: u16 = 10_000;

#[inline]
pub fn gps(_receiver: crate::gnss_profile::Receiver) -> raylar_drivers::gps::GpsConfig {
    use embassy_time::Duration;
    use raylar_drivers::gps::{GpsConfig, GpsModuleCommands, PpsTimingSource};
    GpsConfig {
        duty_cycle: GPS_SLEEP_MODE == GpsSleepMode::HW,
        gps_on_time: Duration::from_secs(crate::settings::GPS_ON_SECONDS),
        gps_off_time: Duration::from_secs(crate::settings::GPS_OFF_SECONDS),
        search_time: Duration::from_secs(300),
        wait_for_frequency_calibration_lock: true,
        phase_qualified_shutdown: Some(crate::settings::gps_phase_config()),
        pps_timing_source: PpsTimingSource::ChainedTimerCapture,
        module_commands: GpsModuleCommands {
            standby: None,
            wake: None,
            hot_start: None,
            warm_start: None,
            cold_start: None,
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_l4_receiver_uses_the_compiled_sleep_policy_and_five_minute_wake_search() {
        use crate::gnss_profile::Receiver;
        use embassy_time::Duration;
        for receiver in [Receiver::M7, Receiver::M8, Receiver::M10] {
            let config = super::gps(receiver);
            assert_eq!(config.search_time, Duration::from_secs(300));
            assert_eq!(config.first_search_time, Duration::from_secs(900));
            assert_eq!(config.duty_cycle, !cfg!(feature = "gps-cyclic"));
            assert!(config.module_commands.standby.is_none());
            assert!(config.module_commands.wake.is_none());
            assert!(config.module_commands.cold_start.is_none());
            assert!(config.wait_for_frequency_calibration_lock);
            assert!(config.phase_qualified_shutdown.is_some());
        }
    }
}
