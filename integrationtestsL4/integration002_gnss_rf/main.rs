//! Standalone interference experiment. No dependency on the Aardwolf app.
#![no_std]
#![no_main]

mod audio;
mod gnss;
mod mic;
mod workload;

use caracal_evo::{sd, stack_probe};
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use defmt::info;
use embassy_executor::Spawner;
use embassy_stm32::{
    gpio::{Input, Level, Output, Pull, Speed},
    rcc::{
        self, AHBPrescaler, APBPrescaler, Hse, HseMode, LsConfig, Pll, PllMul, PllPreDiv, PllQDiv,
        PllRDiv, PllSource, Sysclk,
    },
    sdmmc::{Config as SdConfig, Sdmmc},
    time::Hertz,
};
use embassy_time::{Duration, Instant, Timer};
use integration_test_l4_002_gnss_rf::{sweep_case, sweep_profiles, AudioRun, Mode, AUDIO_PROFILES};
use static_cell::StaticCell;
use {defmt_rtt as _, panic_probe as _};

#[global_allocator]
static HEAP: embedded_alloc::LlffHeap = embedded_alloc::LlffHeap::empty();
static SDMMC: StaticCell<Sdmmc<'static>> = StaticCell::new();
pub static MODE: AtomicU32 = AtomicU32::new(0);
pub static CYCLE: AtomicU32 = AtomicU32::new(0);

pub fn ms() -> u64 {
    Instant::now().as_millis()
}
pub fn setting(value: &str) -> u64 {
    value.parse().unwrap()
}

/// Called only between completed filesystem operations: no SD transfer is live.
/// Keep the card powered/initialized and the divider fixed; gate only SDCLK.
fn sd_clock(active: bool) {
    let enabled = active || cfg!(feature = "sd-clock-always-on");
    embassy_stm32::pac::SDMMC1
        .clkcr()
        .modify(|w| w.set_clken(enabled));
    info!(
        "RFTEST sd_clock ms={} cycle={} mode={} enabled={}",
        ms(),
        CYCLE.load(Relaxed),
        MODE.load(Relaxed),
        enabled
    );
}

// Keep large async filesystem polling phases out of their caller's stack frame.
pub struct Phase<F>(pub F);
impl<F: core::future::Future> core::future::Future for Phase<F> {
    type Output = F::Output;
    #[inline(never)]
    fn poll(
        self: core::pin::Pin<&mut Self>,
        cx: &mut core::task::Context<'_>,
    ) -> core::task::Poll<Self::Output> {
        unsafe { self.map_unchecked_mut(|p| &mut p.0) }.poll(cx)
    }
}

#[embassy_executor::main]
async fn main(spawner: Spawner) -> ! {
    stack_probe::initialize();
    unsafe {
        embedded_alloc::init!(HEAP, 4096);
    }
    let mut config = embassy_stm32::Config::default();
    config.rcc.hse = Some(Hse {
        freq: Hertz(16_000_000),
        mode: HseMode::Oscillator,
    });
    config.rcc.pll = Some(Pll {
        source: PllSource::HSE,
        prediv: PllPreDiv::DIV2,
        mul: PllMul::MUL20,
        divp: None,
        divq: None,
        divr: Some(PllRDiv::DIV2),
    });
    config.rcc.pllsai1 = Some(Pll {
        source: PllSource::HSE,
        prediv: PllPreDiv::DIV2,
        mul: PllMul::MUL12,
        divp: None,
        divq: Some(PllQDiv::DIV2),
        divr: None,
    });
    config.rcc.sys = Sysclk::PLL1_R;
    config.rcc.ahb_pre = AHBPrescaler::DIV1;
    config.rcc.apb1_pre = APBPrescaler::DIV1;
    config.rcc.apb2_pre = APBPrescaler::DIV1;
    config.rcc.mux.clk48sel = rcc::mux::Clk48sel::PLLSAI1_Q;
    config.rcc.ls = LsConfig::off();
    let p = embassy_stm32::init(config);
    let _red = Output::new(p.PB11, Level::High, Speed::Low);
    let _green = Output::new(p.PC3, Level::High, Speed::Low);
    let _blue = Output::new(p.PC1, Level::High, Speed::Low);
    // Match the verified L4 port. Hold GPS powered throughout all five modes.
    let _gps_enable = Output::new(p.PB4, Level::High, Speed::Low);
    let detect = Input::new(p.PC6, Pull::Up);
    let state_seconds = setting(env!("RF_STATE_SECONDS"));
    info!("RFTEST boot schema=1 ms={} state_s={} warmup_s={} sys_hz=80000000 sd_kernel_hz=48000000 sd_bus_hz=24000000 rate={} channels=4 flac_bits=32 flac_block=256 crcl_block=256 crcl_bits=10 crcl_shift=6 dummy_kib_s={} sd_clock_always_on={}",
        ms(),state_seconds,env!("RF_WARMUP_SECONDS"),integration_test_l4_002_gnss_rf::RATE,env!("RF_DUMMY_KIB_S"),cfg!(feature="sd-clock-always-on"));
    info!(
        "RFTEST experiment ms={} name={} dfsdm_startup=channel_sync_v2 profiles={}",
        ms(),
        if cfg!(feature = "audio-low-frequency-sweep") {
            "audio_low_frequency_sweep"
        } else if cfg!(feature = "audio-clock-sweep") {
            "audio_clock_sweep"
        } else {
            "workload_matrix"
        },
        if cfg!(feature = "audio-clock-sweep") {
            sweep_profiles().len()
        } else {
            1
        }
    );
    gnss::start(spawner, p.USART2, p.PA2, p.PA3, p.PB5, p.EXTI5);
    Timer::after_millis(100).await;
    defmt::assert!(detect.is_low(), "RFTEST requires an exFAT SD card");
    let mut sd_config = SdConfig::default();
    sd_config.data_transfer_timeout = 24_000_000;
    let sdmmc = SDMMC.init(Sdmmc::new_4bit(
        p.SDMMC1,
        p.DMA2_CH5,
        sd::Irqs,
        p.PC12,
        p.PD2,
        p.PC8,
        p.PC9,
        p.PC10,
        p.PC11,
        sd_config,
    ));
    let mut fs = Phase(workload::mount(sdmmc)).await;
    // Initialization, file allocation and baud discovery precede the quiet baseline.
    gnss::READY.wait().await;
    let mut dummy = Phase(workload::prepare_dummy(&mut fs)).await;
    sd_clock(false);
    audio::spawner().spawn(
        audio::capture(
            p.PC2, p.PB12, p.PC7, p.PB6, p.PB10, p.DMA1_CH4, p.DMA1_CH5, p.DMA1_CH6, p.DMA1_CH7,
        )
        .unwrap(),
    );
    info!(
        "RFTEST warmup ms={} seconds={}",
        ms(),
        env!("RF_WARMUP_SECONDS")
    );
    Timer::after_secs(setting(env!("RF_WARMUP_SECONDS"))).await;
    let mut cycle = 0u32;
    loop {
        cycle = cycle.checked_add(1).expect("cycle counter overflow");
        CYCLE.store(cycle, Relaxed);
        let (case, round) = if cfg!(feature = "audio-clock-sweep") {
            sweep_case(cycle)
        } else {
            (0, cycle)
        };
        let profile = if cfg!(feature = "audio-clock-sweep") {
            sweep_profiles()[case]
        } else {
            AUDIO_PROFILES[0]
        };
        let (requested_num, requested_den) = profile.requested_ratio();
        info!("RFTEST trial ms={} cycle={} round={} case={} name={} source=sysclk_dfsdm_ckout requested_hz={} requested_num={} requested_den={} pdm_hz={} clock_num=80000000 clock_den={} divider={} slew={} rate={} rate_num=80000000 rate_den={} codec_rate={} sinc=4 fosr={} iosr={} shift={} mic_mode={} duty_ok={}",
            ms(),cycle,round,case,profile.name,profile.requested(),requested_num,requested_den,profile.pdm_hz(),profile.divider,profile.divider,profile.slew(),profile.actual_rate(),profile.rate_den(),integration_test_l4_002_gnss_rf::RATE,profile.fosr(),profile.iosr(),profile.shift(),profile.mic_mode(),profile.duty_ok());
        let modes: &[Mode] = if cfg!(feature = "audio-clock-sweep") {
            &Mode::SWEEP
        } else {
            &Mode::ALL
        };
        for &mode in modes {
            // Transition records bracket file opens/closes and hardware switching.
            MODE.store(0, Relaxed);
            info!(
                "RFTEST transition ms={} cycle={} next={}",
                ms(),
                cycle,
                mode as u32
            );
            sd_clock(mode.sd());
            let files = if mode == Mode::Recording {
                Some(Phase(workload::open_audio(&mut fs, cycle)).await)
            } else {
                None
            };
            if mode.clock() {
                audio::START.signal(AudioRun { profile, mode });
                audio::ARMED.wait().await;
            }
            MODE.store(mode as u32, Relaxed);
            let begun = Instant::now();
            let writes = sd::WRITE_BLOCKS.load(Relaxed);
            let reads = sd::READ_BLOCKS.load(Relaxed);
            let samples = audio::SAMPLES.load(Relaxed);
            info!(
                "RFTEST state ms={} cycle={} mode={} duration_ms={} audio={} sd={} cpu_busy={}",
                ms(),
                cycle,
                mode as u32,
                state_seconds * 1000,
                mode.audio(),
                mode.sd(),
                mode == Mode::Cpu
            );
            let deadline = begun + Duration::from_secs(state_seconds);
            match mode {
                Mode::Quiet => Timer::at(deadline).await,
                Mode::ClockOnly | Mode::CaptureOnly => Timer::at(deadline).await,
                Mode::Cpu => workload::cpu(deadline).await,
                Mode::Sd => Phase(workload::dummy(&mut fs, &mut dummy, deadline)).await,
                Mode::Audio | Mode::Recording => {
                    Phase(workload::audio(&mut fs, files, deadline)).await
                }
            }
            MODE.store(0, Relaxed);
            if mode.clock() {
                audio::STOP.store(true, Relaxed);
                audio::DONE.wait().await;
            }
            sd_clock(false);
            info!("RFTEST end ms={} cycle={} mode={} elapsed_ms={} sd_blocks={} sd_read_blocks={} audio_frames={} audio_errors={} queue_errors={}",
                ms(),cycle,mode as u32,(Instant::now()-begun).as_millis(),
                sd::WRITE_BLOCKS.load(Relaxed).wrapping_sub(writes),sd::READ_BLOCKS.load(Relaxed).wrapping_sub(reads),audio::SAMPLES.load(Relaxed).wrapping_sub(samples),
                audio::ERRORS.load(Relaxed),audio::QUEUE_ERRORS.load(Relaxed));
            if !mode.sd() {
                defmt::assert!(
                    sd::READ_BLOCKS.load(Relaxed) == reads,
                    "RFTEST unexpected SD read activity"
                );
                defmt::assert!(
                    sd::WRITE_BLOCKS.load(Relaxed) == writes,
                    "RFTEST unexpected SD activity"
                );
            }
            if !mode.audio() {
                defmt::assert!(
                    audio::SAMPLES.load(Relaxed) == samples,
                    "RFTEST unexpected audio activity"
                );
            }
            stack_probe::check("state_end");
        }
    }
}
