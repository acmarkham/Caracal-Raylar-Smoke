#[inline]
pub fn gps(receiver: crate::gnss_profile::Receiver) -> raylar_drivers::gps::GpsConfig {
    use embassy_time::Duration;
    use raylar_drivers::gps::{ublox, GpsConfig, GpsModuleCommands, PpsTimingSource};
    GpsConfig {
        gps_on_time: Duration::from_secs(crate::settings::GPS_ON_SECONDS),
        gps_off_time: Duration::from_secs(crate::settings::GPS_OFF_SECONDS),
        wait_for_frequency_calibration_lock: true,
        phase_qualified_shutdown: Some(crate::settings::gps_phase_config()),
        pps_timing_source: PpsTimingSource::ChainedTimerCapture,
        module_commands: GpsModuleCommands {
            standby: Some(receiver.standby()),
            wake: Some(&ublox::WAKE),
            hot_start: None,
            warm_start: None,
            cold_start: None,
        },
        ..Default::default()
    }
}
