mod audio;
#[path = "support.rs"]
#[allow(dead_code)]
mod common;
mod configuration;
mod diagnostics;
mod power;
mod radio;
mod scheduler;
mod storage;
mod config {
    pub use aardwolf::config::*;
}
mod policy {
    pub use aardwolf::policy::*;
}

use defmt::{error, info, unwrap};
use embassy_executor::Spawner;
use embassy_stm32::{bind_interrupts, peripherals};
use embassy_time::{Duration, Instant, Timer};
use embedded_alloc::LlffHeap as Heap;
use raylar_board_v1p0::{Board, Leds};
use raylar_drivers::{
    identity,
    mic_array::stm32::Dma0TimestampHandler,
    stm32_core::{stm32::Stm32CoreDriver, CoreConfig, CoreSupply},
    trng::{stm32::Stm32Trng, TrngConfig},
};
use raylar_location_service::{LocationConfig, LocationResources, LocationService};
use raylar_logging_service::{info as log_info, LoggingResources, LoggingService, ProcessOutcome};
use raylar_radio_service::NodeId;
use raylar_storage_service::StorageService;
use raylar_versioning_service::{
    IdentityConfig, IdentityField, IdentityResources, IdentityVersioningService,
};
use static_cell::StaticCell;
use defmt_rtt as _;

use audio::MICROPHONES;
use storage::{SharedStorage, SystemLogSink, STORAGE_FLAGS};

static SHARED_STORAGE: StaticCell<SharedStorage> = StaticCell::new();
static STORAGE_READY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static STORAGE_SEVERE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Deliberately uninitialised: any accidental allocation fails closed.
#[global_allocator]
static HEAP: Heap = Heap::empty();
static LOGGING: LoggingResources<384, 32> = LoggingResources::new();
static LOCATION: LocationResources<4> = LocationResources::new();
static VERSIONING: IdentityResources<4> = IdentityResources::new();
const GPS_ON_TIME: Duration = Duration::from_secs(config::GPS_ON_SECONDS);
const GPS_STANDBY_TIME: Duration = Duration::from_secs(config::GPS_OFF_SECONDS);

bind_interrupts!(struct MicIrqs {
    GPDMA1_CHANNEL0 => Dma0TimestampHandler, embassy_stm32::dma::InterruptHandler<peripherals::GPDMA1_CH0>;
    GPDMA1_CHANNEL1 => raylar_drivers::mic_array::stm32::Dma1TimestampHandler, embassy_stm32::dma::InterruptHandler<peripherals::GPDMA1_CH1>;
    GPDMA1_CHANNEL2 => raylar_drivers::mic_array::stm32::Dma2TimestampHandler, embassy_stm32::dma::InterruptHandler<peripherals::GPDMA1_CH2>;
    GPDMA1_CHANNEL3 => raylar_drivers::mic_array::stm32::Dma3TimestampHandler, embassy_stm32::dma::InterruptHandler<peripherals::GPDMA1_CH3>;
    GPDMA1_CHANNEL4 => raylar_drivers::mic_array::stm32::Dma4TimestampHandler, embassy_stm32::dma::InterruptHandler<peripherals::GPDMA1_CH4>;
    GPDMA1_CHANNEL5 => raylar_drivers::mic_array::stm32::Dma5TimestampHandler, embassy_stm32::dma::InterruptHandler<peripherals::GPDMA1_CH5>;
});

async fn run(spawner: Spawner) -> ! {
    let reset = Stm32CoreDriver::take_reset_flags();
    let (config, correction) = unwrap!(common::mcu_config_with_hse_error_ppm(
        aardwolf::config::HSE_MEASURED_ERROR_PPM
    ));
    let peripherals = embassy_stm32::init(config);
    let pll_n = correction.integer_n();
    let pll_fracn = correction.fracn();
    correction.apply();
    let supply = if cfg!(feature = "core-smps") {
        CoreSupply::Smps
    } else {
        CoreSupply::Ldo
    };
    let _core = unwrap!(Stm32CoreDriver::init(CoreConfig { supply }));
    let Board {
        leds,
        buzzer,
        buttons,
        gps,
        sd,
        adc_voltages,
        sens_i2c,
        usb_cdc,
        pdm_mic_array,
        ebyte_rf,
        trng,
        flash,
        ..
    } = Board::new(peripherals);
    let node = NodeId::from(identity::init().serials());
    let mut trng = Stm32Trng::new(trng, raylar_board_v1p0::Irqs, TrngConfig::default());
    let boot = match trng.boot_id().await {
        Ok(value) => value as u16,
        Err(error) => {
            error!("TRNG failure {:?}", error);
            loop {
                Timer::after_secs(60).await;
            }
        }
    };
    let system_log = LOGGING.register("Aardwolf");
    let radio_log = LOGGING.register("Radio");
    let audio_log = LOGGING.register("Audio");
    let power_log = LOGGING.register("Power");
    let _ = log_info!(
        system_log,
        "boot node={} boot={} config={} network={} schedule={} band868_hz=868100000 band24_hz=244100000 antenna=unknown firmware={}",
        node.0,
        boot,
        aardwolf::config::CONFIG_ID,
        aardwolf::config::NETWORK_ID,
        aardwolf::config::SCHEDULE_VERSION,
        env!("CARGO_PKG_VERSION")
    );
    let audio_config = aardwolf::config::FLAC_CONFIG;
    let _ = log_info!(
        audio_log,
        "recording mode={} channels={} crcl_block_frames={} crcl_bits={} crcl_min_shift={} arithmetic=i32_in_place algorithm={:?} prediction={:?} crcl_crc={} pcm_sha256={}",
        if cfg!(feature = "hexaphonic") {
            "hexaphonic"
        } else {
            "mono"
        },
        aardwolf::config::AUDIO_CHANNELS,
        aardwolf::config::CRCL_BLOCK_FRAMES,
        aardwolf::config::CRCL_BITS,
        aardwolf::config::CRCL_CONFIG.min_shift,
        aardwolf::config::CRCL_CONFIG.algorithm,
        aardwolf::config::CRCL_CONFIG.prediction,
        !aardwolf::config::CRCL_CONFIG.is_cheap(),
        !aardwolf::config::CRCL_CONFIG.is_cheap()
    );
    let _ = log_info!(
        audio_log,
        "audio config format=flac rate_hz={} channels=1 depth_bits={} block_samples={} prediction={:?} rice_search=exact_bit_counts rice_methods=4,5 partitions=1 fallback=constant,verbatim frame_budget_us={}",
        audio_config.sample_rate_hz,
        audio_config.bits_per_sample,
        audio_config.block_samples,
        audio_config.prediction,
        audio_config.block_samples as u64 * 1_000_000 / u64::from(audio_config.sample_rate_hz)
    );
    let _ = log_info!(
        system_log,
        "reset pin={} brownout={} software={} iwdg={} wwdg={} low_power={} option_byte={}",
        reset.pin,
        reset.brownout,
        reset.software,
        reset.independent_watchdog,
        reset.window_watchdog,
        reset.low_power,
        reset.option_byte
    );
    let _ = log_info!(
        system_log,
        "clock hse_trim_ppm={} pll_n={} pll_fracn={} gps_pps_required={} common_app=true",
        aardwolf::config::HSE_MEASURED_ERROR_PPM,
        pll_n,
        pll_fracn,
        !cfg!(feature = "local-time")
    );
    let _ = log_info!(
        system_log,
        "gps duty initial_until_lock=true on_s={} standby_s={} standby_retains_rail=true",
        GPS_ON_TIME.as_secs(),
        GPS_STANDBY_TIME.as_secs()
    );
    for index in 0..aardwolf::config::ACTIVE_MINUTES {
        if let Ok(profile) = aardwolf::config::profile(index) {
            let _ = log_info!(
                system_log,
                "profile={} configuration={:?} airtime_us={} slot_s={}",
                index + 1,
                profile,
                aardwolf::config::airtime_us(index),
                aardwolf::config::slot_seconds(index)
            );
        }
    }
    info!("Aardwolf boot node={} boot={}", node.0, boot);
    info!(
        "Aardwolf radio_enabled={} sd_diagnostics={} radio_diagnostics={}",
        config::RADIO_ENABLED,
        cfg!(feature = "sd-diagnostics"),
        cfg!(feature = "radio-diagnostics")
    );
    let _ = log_info!(
        system_log,
        "comparison radio_enabled={} radio_reset_held={} sd_diagnostics={} radio_diagnostics={} sd_diagnostic_queue=16 radio_diagnostic_queue=32",
        config::RADIO_ENABLED,
        !config::RADIO_ENABLED,
        cfg!(feature = "sd-diagnostics"),
        cfg!(feature = "radio-diagnostics")
    );

    #[cfg(not(feature = "local-time"))]
    common::start_time_stopped_with_phase_qualified_duty_cycle(
        spawner,
        gps,
        GPS_ON_TIME,
        GPS_STANDBY_TIME,
        config::gps_phase_config(),
    )
    .await;
    #[cfg(feature = "local-time")]
    {
        let label: i64 = env!("L4_BUILD_UNIX").parse().unwrap();
        common::start_fake_time(spawner, gps, label + i64::from(boot) * 180).await;
    }
    let location = LocationService::<4, 9>::new(
        &LOCATION,
        unwrap!(common::GPS_RESOURCES.fix_receiver()).as_dyn(),
        LocationConfig::default(),
    );
    spawner.spawn(unwrap!(location_task(location)));
    let sensor_bus = power::start(spawner, adc_voltages, sens_i2c, usb_cdc, power_log).await;
    radio::start(spawner, ebyte_rf, node, boot, radio_log);
    spawner.spawn(unwrap!(led_task(leds)));
    spawner.spawn(unwrap!(ui_task(buzzer)));

    STORAGE_FLAGS.fetch_or(
        raylar_radio_service::heartbeat_v4::LOGGING_IMPAIRED,
        core::sync::atomic::Ordering::Relaxed,
    );
    // Restore independently of SD availability/initialization. No audio worker
    // exists until the authoritative SD candidate has also been considered.
    let mut journal = raylar_config_service::persistence::Journal::new(
        raylar_config_service::u5::U5Flash::new(flash).expect("U595 flash geometry"),
    );
    configuration::apply(raylar_config_service::SdInput::Missing, &mut journal);
    let (mut backend, card_switch) =
        common::storage_driver_with_switch(sd, mark_storage_failure).await;
    use raylar_storage_service::StorageBackend;
    if let Err(error) = backend.mount().await {
        mark_storage_failure();
        error!("storage mount failed {:?}", error);
        common::pending_forever().await;
    }
    let schedule = configuration::load(&mut backend, journal).await;
    let mut service = unwrap!(StorageService::<_, _, 512, 3, 16_384>::new(
        backend,
        &common::TIME_RESOURCES
    ));
    // Populate exFAT's cached free-cluster count before starting microphone
    // capture. The first full bitmap scan must not consume the PCM ring budget.
    let (total, free, cluster) = match service.space_info().await {
        Ok(Some(space)) => space,
        result => {
            mark_storage_failure();
            error!("storage space initialization failed {:?}", result);
            loop {
                Timer::after_secs(60).await;
            }
        }
    };
    let sd_identity = service.device_identity();
    let mut versioning = IdentityVersioningService::new(&VERSIONING, IdentityConfig::default());
    versioning.set_sd_card_identity(
        sd_identity
            .map(|card| IdentityField::Known(card.into()))
            .unwrap_or(IdentityField::Unavailable),
    );
    let trace = versioning.state();
    versioning.publish();
    let shared = SHARED_STORAGE.init(SharedStorage::new(service));
    let sink = match SystemLogSink::open(shared).await {
        Ok(sink) => sink,
        Err(error) => {
            mark_storage_failure();
            STORAGE_FLAGS.fetch_or(
                raylar_radio_service::heartbeat_v4::LOGGING_IMPAIRED,
                core::sync::atomic::Ordering::Relaxed,
            );
            error!("log open failed {:?}", error);
            loop {
                Timer::after_secs(60).await;
            }
        }
    };
    let mut logging = LoggingService::<_, 384, 32, 512>::new(&LOGGING, sink);
    // Radio diagnostics can fill the queue while the SD card is mounting.
    // Drain it before enqueuing identity records, then persist those records
    // before audio or further diagnostic producers are started.
    let startup_logging = async {
        logging.drain().await?;
        crate::incidents::replay();
        configuration::log_result(system_log);
        let _ = log_info!(
            system_log,
            "storage ready total_bytes={} free_bytes={} cluster_bytes={} write_buffer_bytes=16384",
            total, free, cluster
        );
        let _ = log_info!(
            system_log,
            "versioning device={:08x} node={} board={:?}",
            node.0, node.0, trace.hardware.board_revision
        );
        let _ = log_info!(
            system_log,
            "versioning firmware={:?} source_git={:?} build_utc={:?} build_profile={:?}",
            trace.firmware.version, trace.firmware.git_hash,
            trace.firmware.build_timestamp, trace.firmware.build_profile
        );
        if let Some(card) = sd_identity {
            let _ = log_info!(
                system_log,
                "versioning sd_card=known mid={} oem={:?} product={:?} revision={} serial={} manufactured={}-{:02} capacity_bytes={}",
                card.manufacturer_id, card.oem_id, card.product_name,
                card.product_revision, card.serial_number,
                card.manufacture_year, card.manufacture_month, card.capacity_bytes
            );
        } else {
            let _ = log_info!(system_log, "versioning sd_card=unavailable");
        }
        let _ = log_info!(
            system_log,
            "versioning gps_module={:?} radio_module={:?}",
            trace.hardware.gps_module, trace.hardware.radio_module
        );
        logging.drain().await?;
        logging.checkpoint().await
    }.await;
    if let Err(error) = startup_logging {
        mark_storage_failure();
        error!("startup identity logging failed {:?}", error);
        loop {
            Timer::after_secs(60).await;
        }
    }
    STORAGE_FLAGS.store(0, core::sync::atomic::Ordering::Relaxed);
    crate::incidents::checkpointed();
    STORAGE_READY.store(true, core::sync::atomic::Ordering::Relaxed);
    spawner.spawn(unwrap!(logging_task(logging)));
    spawner.spawn(unwrap!(storage::diagnostics_task(
        LOGGING.register("Storage")
    )));
    spawner.spawn(unwrap!(diagnostics::sensors_task(
        sensor_bus,
        LOGGING.register("Sensor")
    )));
    spawner.spawn(unwrap!(diagnostics::cpu_task(LOGGING.register("Cpu"))));
    spawner.spawn(unwrap!(diagnostics::time_task(LOGGING.register("Time"))));
    spawner.spawn(unwrap!(diagnostics::gps_task(LOGGING.register("Gps"))));
    spawner.spawn(unwrap!(diagnostics::location_task(
        LOGGING.register("Location")
    )));
    audio::start(spawner, pdm_mic_array, shared, node.0, boot, audio_log);
    spawner.spawn(unwrap!(scheduler::task(
        schedule,
        LOGGING.register("Scheduler")
    )));
    spawner.spawn(unwrap!(removal_task(buttons, card_switch)));
    loop {
        Timer::after_secs(60).await;
    }
}

#[embassy_executor::task]
async fn location_task(service: LocationService<4, 9>) -> ! {
    service.run().await
}

fn mark_storage_failure() {
    STORAGE_FLAGS.fetch_or(
        raylar_radio_service::heartbeat_v4::STORAGE_UNAVAILABLE
            | raylar_radio_service::heartbeat_v4::LOGGING_IMPAIRED,
        core::sync::atomic::Ordering::Relaxed,
    );
    STORAGE_SEVERE.store(true, core::sync::atomic::Ordering::Relaxed);
}

#[embassy_executor::task]
async fn logging_task(mut service: LoggingService<'static, SystemLogSink, 384, 32, 512>) -> ! {
    let mut next_flush = Instant::now() + Duration::from_secs(10);
    loop {
        if aardwolf::safe_removal::REMOVAL.requested() {
            // Keep draining while the recorder finalizes the FLAC/CRCL pair.
            if aardwolf::safe_removal::REMOVAL.audio_is_closed() {
                let result = async {
                    service.drain().await?;
                    service.flush().await
                }
                .await;
                if result.is_err() || service.into_sink().close().await.is_err() {
                    mark_storage_failure();
                    common::pending_forever().await;
                }
                aardwolf::safe_removal::REMOVAL.ready();
                info!("SD SAFE ready: audio and syslog closed, filesystem unmounted");
                common::pending_forever().await;
            }
        }
        match service.process_one().await {
            Ok(ProcessOutcome::Written) => {}
            Ok(ProcessOutcome::Empty) => Timer::after_millis(100).await,
            Err(error) => {
                STORAGE_FLAGS.fetch_or(
                    raylar_radio_service::heartbeat_v4::LOGGING_IMPAIRED,
                    core::sync::atomic::Ordering::Relaxed,
                );
                error!("logging write failed {:?}", error);
                Timer::after_secs(1).await;
            }
        }
        if Instant::now() >= next_flush {
            if service.checkpoint().await.is_err() {
                STORAGE_FLAGS.fetch_or(
                    raylar_radio_service::heartbeat_v4::LOGGING_IMPAIRED,
                    core::sync::atomic::Ordering::Relaxed,
                );
            }
            next_flush = Instant::now() + Duration::from_secs(10);
        }
    }
}

#[embassy_executor::task]
async fn led_task(leds: Leds<'static>) -> ! {
    use raylar_drivers::{gps::OperatingState, leds as ld};
    let Leds {
        sys_gps_green,
        sys_gps_red,
        sys_main_red,
        sys_main_green,
        sys_sd_blue,
    } = leds;
    let mut leds = ld::init(ld::LedResources {
        sys_gps_green,
        sys_gps_red,
        sys_main_red,
        sys_main_green,
        sys_sd_blue,
    });
    let mut observed_anchors = common::TIME_RESOURCES.time_state().accepted_anchors;
    let mut last_rx = 0u32;
    let mut last_tx = 0u32;
    let mut last_audio = 0u32;
    loop {
        if aardwolf::safe_removal::REMOVAL.is_ready() {
            let on = (Instant::now().as_millis() / 250) % 2 == 0;
            for name in [ld::LedName::SysMainRed, ld::LedName::SysGpsRed] {
                leds.off(name);
            }
            for name in [
                ld::LedName::SysMainGreen,
                ld::LedName::SysGpsGreen,
                ld::LedName::SysSdBlue,
            ] {
                if on {
                    leds.on(name);
                } else {
                    leds.off(name);
                }
            }
            Timer::after_millis(10).await;
            continue;
        }
        let gps = common::GPS_RESOURCES.stats();
        let rx = radio::VALID_RX.load(core::sync::atomic::Ordering::Relaxed);
        let tx = radio::COMPLETED_TX.load(core::sync::atomic::Ordering::Relaxed);
        let audio = audio::AUDIO_FRAMES_ENCODED.load(core::sync::atomic::Ordering::Relaxed);
        let time = common::TIME_RESOURCES.time_state();
        if policy::gps_green_on(
            gps.powered && gps.operating_state.is_tracking(),
            matches!(
                gps.operating_state,
                OperatingState::Searching | OperatingState::Reacquiring
            ),
            &time,
            &mut observed_anchors,
        ) {
            leds.on(ld::LedName::SysGpsGreen);
        } else {
            leds.off(ld::LedName::SysGpsGreen);
        }
        if rx != last_rx {
            leds.on(ld::LedName::SysMainGreen);
        } else {
            leds.off(ld::LedName::SysMainGreen);
        }
        if tx != last_tx {
            leds.on(ld::LedName::SysGpsRed);
        } else {
            leds.off(ld::LedName::SysGpsRed);
        }
        if audio != last_audio {
            leds.on(ld::LedName::SysSdBlue);
        } else {
            leds.off(ld::LedName::SysSdBlue);
        }
        last_rx = rx;
        last_tx = tx;
        last_audio = audio;
        if severe_error() {
            leds.on(ld::LedName::SysMainRed);
        } else {
            leds.off(ld::LedName::SysMainRed);
        }
        // Poll receiver state even without Time publications; standby clears
        // GPS green within 50 ms. Buzzer playback runs independently.
        for (id, name) in [
            ld::LedName::SysMainRed,
            ld::LedName::SysMainGreen,
            ld::LedName::SysSdBlue,
            ld::LedName::SysGpsRed,
            ld::LedName::SysGpsGreen,
        ]
        .into_iter()
        .enumerate()
        {
            if id == 0 && severe_error() {
                continue;
            }
            if let Some(on) = aardwolf::outputs::led(id as u8) {
                if on {
                    leds.on(name);
                } else {
                    leds.off(name);
                }
            }
        }
        Timer::after_millis(50).await;
    }
}

fn severe_error() -> bool {
    STORAGE_SEVERE.load(core::sync::atomic::Ordering::Relaxed)
        || (STORAGE_READY.load(core::sync::atomic::Ordering::Relaxed)
            && STORAGE_FLAGS.load(core::sync::atomic::Ordering::Relaxed) != 0)
        || audio::recording_warning()
}

#[embassy_executor::task]
async fn ui_task(buzzer: raylar_board_v1p0::Buzzer<'static>) -> ! {
    use raylar_drivers::buzzer as bz;
    let mut buzzer = bz::init(bz::BuzzerResources {
        timer: buzzer.tim,
        pin: buzzer.pin,
    });
    let _ = buzzer
        .play_tone(bz::PitchHz(900), Duration::from_millis(80), bz::Volume(80))
        .await;
    let mut last_rx = 0u32;
    let mut first_fix_signalled = false;
    let mut lock_signalled = false;
    let mut severe_signalled = false;
    let mut removal_signalled = false;
    loop {
        if aardwolf::safe_removal::REMOVAL.is_ready()
            || (aardwolf::safe_removal::REMOVAL.requested() && !severe_error())
        {
            if aardwolf::safe_removal::REMOVAL.is_ready() && !removal_signalled {
                removal_signalled = true;
                let _ = buzzer
                    .play_tone(
                        bz::PitchHz(1_600),
                        Duration::from_millis(200),
                        bz::Volume(80),
                    )
                    .await;
            }
            Timer::after_millis(10).await;
            continue;
        }
        if let Some((hz, ms)) = aardwolf::outputs::take_beep() {
            defmt::info!("RPC BEEP hz={} duration_ms={}", hz, ms);
            let _ = buzzer
                .play_tone(
                    bz::PitchHz(hz),
                    Duration::from_millis(u64::from(ms)),
                    bz::Volume(80),
                )
                .await;
        }
        let gps = common::GPS_RESOURCES.stats();
        let rx = radio::VALID_RX.load(core::sync::atomic::Ordering::Relaxed);
        if cfg!(feature = "bench-rx-beep") && rx != last_rx {
            let _ = buzzer
                .play_tone(
                    bz::PitchHz(1_500),
                    Duration::from_millis(20),
                    bz::Volume(35),
                )
                .await;
        }
        last_rx = rx;
        if !first_fix_signalled && gps.got_first_fix {
            first_fix_signalled = true;
            let _ = buzzer
                .play_tone(
                    bz::PitchHz(1_100),
                    Duration::from_millis(70),
                    bz::Volume(80),
                )
                .await;
        }
        if !lock_signalled
            && common::TIME_RESOURCES
                .time_state()
                .frequency_calibration_locked
        {
            lock_signalled = true;
            let _ = buzzer
                .play_tone(
                    bz::PitchHz(1_350),
                    Duration::from_millis(70),
                    bz::Volume(80),
                )
                .await;
        }
        if severe_error() && !severe_signalled {
            severe_signalled = true;
            let _ = buzzer
                .play_tone(
                    bz::PitchHz(380),
                    Duration::from_millis(150),
                    bz::Volume(100),
                )
                .await;
        }
        Timer::after_millis(50).await;
    }
}

#[embassy_executor::task]
async fn removal_task(
    buttons: raylar_board_v1p0::Buttons<'static>,
    switch: embassy_stm32::gpio::Input<'static>,
) -> ! {
    use aardwolf::safe_removal::{Contact, ReadyWindow, REMOVAL};
    let mut pressed = Contact::default();
    let mut released = Contact::default();
    let mut absent = Contact::default();
    let mut armed = false;
    let mut window = None;
    loop {
        if released.stable(buttons.user.is_high()) {
            armed = true;
        }
        if pressed.stable(buttons.user.is_low()) && armed {
            if REMOVAL.request() {
                info!("SD SAFE requested by USER button");
            }
            armed = false;
        }
        if !REMOVAL.is_ready() && absent.stable(switch.is_high()) {
            mark_storage_failure();
        }
        if REMOVAL.is_ready() {
            let now = Instant::now().as_millis();
            let window = window.get_or_insert_with(|| ReadyWindow::new(now));
            if window.restart(now, switch.is_high()) && buttons.user.is_high() {
                info!("SD SAFE clean reset; reloading /config.caracal");
                cortex_m::peripheral::SCB::sys_reset();
            }
        }
        Timer::after_millis(10).await;
    }
}
