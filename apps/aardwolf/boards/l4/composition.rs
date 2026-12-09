// Aardwolf Evo L4: four synchronous microphones, paired FLAC/CRCL and shared time.
#[cfg(feature = "mono")]
mod audio;
#[cfg(not(feature = "mono"))]
#[path = "quad_audio.rs"]
mod audio;
mod configuration;
mod diagnostics;
mod fault;
mod gnss;
mod gnss_diagnostics;
#[cfg(feature = "local-time")]
mod local_time;
mod quad;
#[cfg(all(
    not(feature = "mono"),
    feature = "bench-codec",
    not(feature = "bench-l4-minute")
))]
mod quad_fixture;
mod setup;
mod streams;
mod ui;
#[cfg(feature = "mono")]
mod verify;
#[cfg(not(feature = "mono"))]
#[path = "quad_verify.rs"]
mod verify;
use aardwolf::*;
use caracal_evo::{capture, dfsdm, sd, stack_probe};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use defmt_rtt as _;
use embassy_executor::Spawner;
#[cfg(not(feature = "local-time"))]
use embassy_stm32::usart::{self, BufferedUart};
use embassy_stm32::{
    gpio::{Input, Level, Output, Pull, Speed},
    pac,
    rcc::{self, *},
    sdmmc::{Config as SdConfig, Sdmmc},
    time::Hertz,
};
use embassy_time::{Duration, Instant, Timer};
use raylar_audio_recorder_service::AudioRecorderError;
#[cfg(feature = "mono")]
use raylar_audio_recorder_service::{AudioRecorder, AudioRecorderConfig};
use raylar_audiosource::{AudioFormat, AudioSource};
use raylar_drivers::gps::GpsResources;
use raylar_location_service::LocationResources;
use raylar_logging_service::{LoggingResources, LoggingService};
#[cfg(feature = "mono")]
use raylar_storage_service::StorageLayout;
use raylar_time_service::{TimeResources, UtcTimestamp};
#[cfg(any(feature = "mono", not(feature = "local-time")))]
use static_cell::ConstStaticCell;
use static_cell::StaticCell;

const AUDIO_CAPACITY: usize = if cfg!(feature = "mono") {
    4096
} else if cfg!(feature = "test-l4-32k-quad") {
    // Borrowed GPS state and zero-cost disabled probes leave room for 1280
    // quad frames (40 ms at 32 kHz), real GPS and 2 KiB stream buffers.
    5120
} else if cfg!(all(feature = "local-time", not(feature = "bench-codec"))) {
    6144
} else {
    5120
};
const STREAM_COUNT: usize = if cfg!(any(feature = "mono", feature = "bench-l4-mic1")) {
    2
} else {
    3
};
static AUDIO: AudioSource<AUDIO_CAPACITY, 1> =
    AudioSource::new(AudioFormat::new(SAMPLE_RATE, CHANNELS as u8, 1_000_000));
static TIME: TimeResources<2, 2> = TimeResources::new();
static GPS: GpsResources<128, 4, 8, 2> = GpsResources::new();
static LOCATION: LocationResources<2> = LocationResources::new();
static LOGGING: LoggingResources<192, 8> = LoggingResources::new();
static SDMMC: StaticCell<Sdmmc<'static>> = StaticCell::new();
#[cfg(not(feature = "local-time"))]
static UART_RX: ConstStaticCell<[u8; 2048]> = ConstStaticCell::new([0; 2048]);
#[cfg(not(feature = "local-time"))]
static UART_TX: ConstStaticCell<[u8; 128]> = ConstStaticCell::new([0; 128]);
static CONSUMED_SAMPLES: AtomicU32 = AtomicU32::new(0);
static MAX_CODEC_US: AtomicU32 = AtomicU32::new(0);
#[cfg(all(feature = "mono", not(feature = "wav")))]
static ENCODED: ConstStaticCell<[u8; FLAC_ENCODE_BYTES]> =
    ConstStaticCell::new([0; FLAC_ENCODE_BYTES]);
#[cfg(all(feature = "mono", not(feature = "wav")))]
static PCM: ConstStaticCell<[i32; FLAC_BLOCK]> = ConstStaticCell::new([0; FLAC_BLOCK]);
static MAX_BACKLOG: AtomicU32 = AtomicU32::new(0);
use aardwolf::recording::READER_SILENCE_FRAMES as RETENTION_SILENCE_FRAMES;
static ARMED: AtomicBool = AtomicBool::new(false);
#[global_allocator]
static HEAP: embedded_alloc::LlffHeap = embedded_alloc::LlffHeap::empty();

// Polling frames, including filesystem temporaries, must fit the SRAM2 stack.
pub struct Phase<F>(pub F);
impl<F: core::future::Future> core::future::Future for Phase<F> {
    type Output = F::Output;
    #[inline(never)]
    fn poll(
        self: core::pin::Pin<&mut Self>,
        cx: &mut core::task::Context<'_>,
    ) -> core::task::Poll<Self::Output> {
        // SAFETY: the pinned inner future is never moved or replaced.
        unsafe { self.map_unchecked_mut(|s| &mut s.0) }.poll(cx)
    }
}

async fn run(spawner: Spawner) -> ! {
    stack_probe::initialize();
    #[cfg(feature = "bench-l4-profile")]
    unsafe {
        let mut core = cortex_m::Peripherals::steal();
        core.DCB.enable_trace();
        core.DWT.enable_cycle_counter();
    }
    unsafe {
        embedded_alloc::init!(HEAP, 3072);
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
    let mut journal = raylar_config_service::persistence::Journal::new(
        raylar_config_service::l4::L4Flash::new(p.FLASH).expect("L476 flash geometry"),
    );
    configuration::apply(raylar_config_service::SdInput::Missing, &mut journal);
    // Bulk SD traffic must not preempt the microphone drain executor (P1).
    // DMA1 audio completion and the system timer retain their P0 priority.
    {
        use embassy_stm32::interrupt::{InterruptExt, Priority};
        embassy_stm32::interrupt::SDMMC1.set_priority(Priority::P2);
        embassy_stm32::interrupt::DMA2_CHANNEL5.set_priority(Priority::P2);
    }
    let red = Output::new(p.PB11, Level::High, Speed::Low);
    let green = Output::new(p.PC3, Level::High, Speed::Low);
    let blue = Output::new(p.PC1, Level::High, Speed::Low);
    let detect = Input::new(p.PC6, Pull::Up);
    let enable = embassy_stm32::gpio::Output::new(p.PB4, embassy_stm32::gpio::Level::High, embassy_stm32::gpio::Speed::Low);
    let buzzer = caracal_evo::buzzer::Buzzer::new(p.TIM8, p.PB14);
    spawner.spawn(ui::task(red, blue, green, detect, buzzer).unwrap());
    Timer::after_millis(100).await;
    if fault::active() {
        fault::park(fault::Fault::SdRemoved).await;
    }
    defmt::assert!(pac::TIM5.psc().read() == 79);
    defmt::assert!(rcc::clocks(&p.RCC).sys.to_hertz().unwrap().0 == 80_000_000);
    defmt::assert!(rcc::clocks(&p.RCC).pllsai1_q.to_hertz().unwrap().0 == 48_000_000);
    defmt::info!(
        "AARDWOLF L4 boot app=aardwolf uid={} git={} codec={} bits={} block={} predictor=Fixed1 gps_off_s={}",
        embassy_stm32::uid::uid_hex(),
        env!("L4_GIT"),
        CODEC,
        SOURCE_BITS,
        FLAC_BLOCK,
        config::GPS_OFF_SECONDS
    );
    // A fresh hardware random boot ID binds companion files across resets.
    streams::BOOT_ID.store(quad::boot_id(p.RNG), Relaxed);
    #[cfg(not(feature = "local-time"))]
    {
        let chain = capture::start(p.TIM3, p.TIM2, p.PB5);
        defmt::info!("AARDWOLF L4 PPS uncertainty_us={}", chain.uncertainty_us);
        let mut uart_config = usart::Config::default();
        uart_config.baudrate = 38400;
        uart_config.eager_reads = Some(1);
        let uart = BufferedUart::new(
            p.USART2,
            p.PA3,
            p.PA2,
            UART_TX.take(),
            UART_RX.take(),
            gnss::Irqs,
            uart_config,
        )
        .unwrap();
        spawner.spawn(gnss::time_task().unwrap());
        spawner.spawn(gnss::anchors_task().unwrap());
        spawner.spawn(gnss::location_task().unwrap());
        spawner.spawn(gnss::quality_task().unwrap());
        spawner.spawn(gnss::driver_task(uart, gnss::Pps { _chain: chain }, enable).unwrap());
        GPS.command_sender()
            .send(raylar_drivers::gps::GpsCommand::Start)
            .await;
    }
    #[cfg(feature = "local-time")]
    {
        let _ = enable;
        spawner.spawn(gnss::time_task().unwrap());
        spawner.spawn(local_time::task().unwrap());
    }
    let mut sd_config = SdConfig::default();
    sd_config.data_transfer_timeout = setup::SD_CLOCK_HZ;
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
    let startup_pcm = quad::take_pcm();
    let setup::Setup {
        old_log_length,
        serial,
        log_stream,
        schedule,
    } = Phase(setup::storage(
        sdmmc,
        journal,
        quad::startup_bytes(startup_pcm),
    ))
    .await;
    streams::LOG_OPEN.store(true, Relaxed);
    streams::opened();
    let mut logging = LoggingService::<_, 192, 8, 256>::new(
        &LOGGING,
        streams::Syslog {
            stream: log_stream,
            bytes: 0,
            hash: FNV_INITIAL,
            old_length: old_log_length,
        },
    );
    streams::log(format_args!(
        "startup app=aardwolf target=L4Evo mode={} firmware={} git={} build_unix={}",
        if cfg!(feature = "local-time") {
            "LOCAL-TIME-BENCH"
        } else {
            "REAL-GPS"
        },
        env!("CARGO_PKG_VERSION"),
        env!("L4_GIT"),
        env!("L4_BUILD_UNIX")
    ));
    streams::CARD_SERIAL.store(serial, Relaxed);
    streams::log(format_args!("version profile=release git_state={} board_revision=Unknown runtime_crc32=Unavailable build_crc32=Unavailable",env!("L4_GIT_STATE")));
    streams::log(format_args!(
        "device node_id={:08x}",
        caracal_evo::identity::uid().serials().serial_32
    ));
    streams::log(format_args!("identity uid={} sd_serial={:08x} gps=ublox_autodetect radio=absent battery=absent button=absent",embassy_stm32::uid::uid_hex(),serial));
    let version = gnss::VERSION.lock(|s| s.borrow().clone());
    streams::log(format_args!(
        "gps_version {}",
        if version.is_empty() {
            "Unavailable (discovery pending)"
        } else {
            version.as_str()
        }
    ));
    let sample_rate = configuration::sample_rate();
    let hardware = configuration::hardware_profile();
    streams::log(format_args!("policy channels={} rate={} reference={} bits=32 flac_block={} crcl_block={} crcl_bits=10 min_shift=6 segment_s=60",configuration::channels(),sample_rate,CODEC,FLAC_BLOCK,SPATIAL_BLOCK));
    defmt::info!("L4 HARDWARE AUDIO rate={} channels={} pdm={} sinc={} fosr={} iosr={} right_shift={} software_filter=false", sample_rate, configuration::channels(), caracal_evo::pcm::PDM_HZ, caracal_evo::pcm::SINC_ORDER, hardware.fosr, caracal_evo::pcm::IOSR, hardware.right_shift);
    defmt::info!("L4 SD BUFFER bytes_per_stream={} streams={} total_buffer_bytes={} source_capacity_scalars={}", streams::WRITE_BUFFER_BYTES, STREAM_COUNT, streams::WRITE_BUFFER_BYTES * STREAM_COUNT, AUDIO_CAPACITY);
    if let Err(error) = Phase(logging.drain()).await {
        defmt::error!("L4 startup syslog drain failed: {}", error);
        fault::park(fault::Fault::Storage).await;
    }
    if let Err(error) = Phase(logging.flush()).await {
        defmt::error!("L4 startup syslog flush failed: {}", error);
        fault::park(fault::Fault::Storage).await;
    }
    #[cfg(feature = "wav")]
    let mut recorder = AudioRecorder::<_, _, AUDIO_CAPACITY, 1, 4096>::new(
        &AUDIO,
        streams::Recording::new(),
        streams::metadata(),
        AudioRecorderConfig {
            recording_seconds: SEGMENT_SECONDS,
            storage_layout: StorageLayout::HourlyFolders,
        },
    )
    .unwrap();
    #[cfg(all(feature="mono",not(feature = "wav")))]
    let mut recorder = AudioRecorder::<_, _, AUDIO_CAPACITY, 1, FLAC_ENCODE_BYTES, FLAC_BLOCK>::new_flac_with_buffers(
        &AUDIO, streams::Recording::new(), streams::metadata(),
        AudioRecorderConfig { recording_seconds: SEGMENT_SECONDS, storage_layout: StorageLayout::HourlyFolders },
        raylar_audio_recorder_service::FlacConfig { sample_rate_hz: SAMPLE_RATE, bits_per_sample: SOURCE_BITS,
            block_samples: FLAC_BLOCK, prediction: raylar_audio_recorder_service::FlacPrediction::Fixed(1) },
        ENCODED.take(), PCM.take(),
    ).unwrap();
    #[cfg(not(feature = "mono"))]
    let mut recorder = {
        AUDIO
            .reconfigure_stopped(AudioFormat::new(
                sample_rate,
                configuration::channels(),
                1_000_000,
            ))
            .unwrap();
        quad::recorder(startup_pcm)
    };
    spawner.spawn(diagnostics::cpu_task().unwrap());
    spawner.spawn(configuration::scheduler_task(schedule).unwrap());
    #[cfg(feature = "mono")]
    spawner.spawn(audio::capture(p.PC2, p.PB12, p.DMA1_CH4).unwrap());
    #[cfg(not(feature = "mono"))]
    audio::spawner().spawn(
        audio::capture(
            p.PC2, p.PB12, p.PC7, p.PB6, p.PB10, p.DMA1_CH4, p.DMA1_CH5, p.DMA1_CH6, p.DMA1_CH7,
        )
        .unwrap(),
    );
    aardwolf::safe_removal::REMOVAL.audio_started();
    let (_, syslog) = Phase(embassy_futures::join::join(
        Phase(recording_session(&mut recorder)),
        Phase(logging_session(logging)),
    ))
    .await;
    audio::DONE.wait().await;
    #[cfg(feature = "bench-l4-profile")]
    {
        // Drain nonblocking RTT before exporting the burst of stage counters.
        // Capture, logging and all measured spans have already stopped.
        Timer::after_millis(60).await;
        for stage in raylar_stage_profiling::STAGES {
            let s = raylar_stage_profiling::snapshot(stage);
            defmt::info!(
                "L4 PROFILE stage={} calls={} cycles={} max_cycles={} wall_us={} bytes={}",
                stage.name(),
                s.calls,
                s.cycles,
                s.max_cycles,
                s.wall_us,
                s.bytes
            );
            Timer::after_millis(20).await;
        }
    }
    defmt::assert!(
        cfg!(any(feature = "bench-audio-ui", feature = "bench-codec"))
            || (cfg!(feature = "bench-gps-cycle") && gnss::BENCH_FINISH.load(Relaxed))
    );
    defmt::assert!(
        streams::OPEN.load(Relaxed) == 0 && streams::MAX_OPEN.load(Relaxed) == STREAM_COUNT as u32
    );
    defmt::assert!(audio::DMA_ERRORS.load(Relaxed) == 0 && capture::FAULTS.load(Relaxed) == 0);
    #[cfg(all(feature = "bench-glitches", not(feature = "mono")))]
    defmt::assert!(
        audio::DMA_RECOVERIES.load(Relaxed) > 0
            && audio::DMA_SILENCE_FRAMES.load(Relaxed) > 0
            && RETENTION_SILENCE_FRAMES.load(Relaxed) > 0
    );
    defmt::assert!(
        streams::CLOSED.load(Relaxed) == recorder.storage().opened
            && streams::CLOSED.load(Relaxed)
                >= if cfg!(any(feature = "bench-audio-ui", feature = "bench-codec")) {
                    BENCH_RECORDING_SEGMENTS
                } else {
                    10
                }
    );
    defmt::assert!(
        cfg!(any(feature = "bench-audio-ui", feature = "bench-codec"))
            || (TIME.time_state().frequency_calibration_locked
                && GPS.stats().num_phase_qualified_shutdowns > 0
                && gnss::SLEEPS.load(Relaxed) >= 2
                && gnss::VERSIONS.load(Relaxed) >= 3)
    );
    recorder.storage_mut().export_fixture().await;
    let device = Phase(setup::unmount()).await;
    Phase(verify::files(device, recorder.storage_mut(), &syslog)).await;
    stack_probe::check("verified");
    defmt::info!("AARDWOLF L4 PASS segments={} dma_errors={} backlog_max={} copy_max_us={} append_max_us={} syslog_bytes={} log_checkpoints={} gps_sleeps={} gps_wakes={} calibrated_ppb={}",streams::CLOSED.load(Relaxed),audio::DMA_ERRORS.load(Relaxed),MAX_BACKLOG.load(Relaxed),audio::MAX_COPY_US.load(Relaxed),streams::MAX_APPEND_US.load(Relaxed),syslog.bytes,streams::LOG_CHECKPOINTS_DURING_AUDIO.load(Relaxed),gnss::SLEEPS.load(Relaxed),gnss::WAKES.load(Relaxed),TIME.time_state().calibrated_frequency_error_ppb);
    loop {
        Timer::after_secs(60).await;
    }
}

#[cfg(feature = "wav")]
type Recorder = AudioRecorder<
    'static,
    streams::Recording,
    raylar_audio_recorder_service::TimeMetadataSource<'static, 2, 2>,
    AUDIO_CAPACITY,
    1,
    4096,
>;
#[cfg(all(feature = "mono", not(feature = "wav")))]
type Recorder = AudioRecorder<
    'static,
    streams::Recording,
    raylar_audio_recorder_service::TimeMetadataSource<'static, 2, 2>,
    AUDIO_CAPACITY,
    1,
    FLAC_ENCODE_BYTES,
    FLAC_BLOCK,
    raylar_audio_recorder_service::BorrowedBuffers<'static, FLAC_ENCODE_BYTES, FLAC_BLOCK>,
>;
#[cfg(not(feature = "mono"))]
type Recorder = quad::Recorder;
async fn recording_session(recorder: &mut Recorder) {
    let mut capture_started = false;
    loop {
        if aardwolf::safe_removal::REMOVAL.requested() {
            Phase(recorder.stop()).await.unwrap();
            #[cfg(not(feature = "mono"))]
            Phase(recorder.storage_mut().finish_prepared()).await.unwrap();
            if capture_started {
                audio::PAUSE.store(true, Relaxed);
                audio::DONE.wait().await;
            }
            ARMED.store(false, Relaxed);
            aardwolf::safe_removal::REMOVAL.audio_closed();
            core::future::pending::<()>().await;
        }
        #[cfg(not(feature = "mono"))]
        if configuration::pending() {
            Phase(recorder.storage_mut().finish_prepared()).await.unwrap();
            if capture_started {
                audio::PAUSE.store(true, Relaxed);
                audio::DONE.wait().await;
                capture_started = false;
            }
            let request = configuration::CONTROL.request();
            if !configuration::CONTROL.runnable(request) {
                Timer::after_millis(50).await;
                continue;
            }
            configuration::commit(request);
            recorder.reconfigure_stopped(request.format(), quad::config()).unwrap();
            audio::PAUSE.store(false, Relaxed);
            streams::log(format_args!("audio reconfigured rate={} channels={} revision={} enabled={} new_file=true",
                request.rate, request.channels, request.revision, request.enabled));
        }
        // Scheduled recording must respond in the current slot. Waiting for
        // another minute after the entry RPC misses a one-minute on/off slot.
        // Warm each new DMA epoch once UTC and the scheduled request are valid.
        // start_at resets the reader so warmup PCM is never written later.
        if configuration::scheduled() && configuration::enabled() && !capture_started {
            while TIME.current_utc().is_err() {
                if aardwolf::safe_removal::REMOVAL.requested() { break; }
                Timer::after_millis(10).await;
            }
            if aardwolf::safe_removal::REMOVAL.requested() { continue; }
            let published = audio::PUBLISHED_BLOCKS.load(Relaxed);
            audio::START.signal(Instant::now());
            capture_started = true;
            while audio::PUBLISHED_BLOCKS.load(Relaxed) == published {
                if fault::active() {
                    fault::park(fault::Fault::Audio).await;
                }
                Timer::after_millis(5).await;
            }
        }
        if TIME.current_utc().is_err() || !configuration::enabled() {
            Timer::after_millis(5).await;
            continue;
        }
        #[cfg(not(feature = "mono"))]
        if configuration::scheduled() && configuration::channels() == 1 {
            if let Err(error) = Phase(recorder.storage_mut().preflight()).await {
                defmt::error!("AARDWOLF L4 admission {}", error);
                fault::park(fault::Fault::Storage).await;
            }
        }
        let time = TIME.time_state();
        let now = time.system_to_utc_holdover(Instant::now()).unwrap();
        let scheduled = configuration::scheduled();
        let mut next = if scheduled {
            now.as_micros()
        } else {
            policy::next_minute(now.as_micros())
        };
        if !scheduled && next - now.as_micros() < 4_000_000 {
            next += 60_000_000;
        }
        let start = time
            .utc_to_system_holdover(UtcTimestamp::from_micros(next))
            .unwrap();
        CONSUMED_SAMPLES.store(0, Relaxed);
        ARMED.store(true, Relaxed);
        let initial_capture = !capture_started;
        if initial_capture {
            audio::START.signal(start);
            capture_started = true;
        }
        // Establish the mono reader cursor before opening the SD stream. Its
        // retained PCM covers file creation; the expensive free-space scan was
        // already completed during the preceding disabled interval.
        #[cfg(not(feature = "mono"))]
        if scheduled && configuration::channels() == 1 {
            Phase(recorder.start_at(UtcTimestamp::from_micros(next)))
                .await
                .unwrap();
        }
        if !cfg!(feature = "wav") {
            if let Err(error) = Phase(
                recorder
                    .storage_mut()
                    .prepare_at(UtcTimestamp::from_micros(next)),
            )
            .await
            {
                defmt::error!("AARDWOLF L4 preallocate {}", error);
                fault::park(fault::Fault::Storage).await;
            }
        }
        // After a scheduled pause DMA is already publishing. Reset the reader
        // at the chosen start, otherwise the minute wait would retain stale PCM
        // and turn the disabled interval into artificial retention-loss silence.
        if !initial_capture && !scheduled {
            removal_aware_wait(start).await;
            if !configuration::enabled() || aardwolf::safe_removal::REMOVAL.requested() {
                ARMED.store(false, Relaxed);
                continue;
            }
        }
        // Prepare the filesystem/cache before any PCM is published. Paired headers
        // retain the actual first source-frame index and timestamp on first read.
        // Large-card bitmap scans and first-directory allocation have no DMA deadline.
        if let Err(error) = Phase(recorder.start_at(UtcTimestamp::from_micros(next))).await {
            defmt::error!("AARDWOLF L4 prepare {}", error);
            fault::park(fault::Fault::Storage).await;
        }
        defmt::assert!(
            !initial_capture || Instant::now() < start,
            "AARDWOLF L4 storage preparation missed UTC start"
        );
        removal_aware_wait(start).await;
        if !configuration::enabled() || aardwolf::safe_removal::REMOVAL.requested() {
            recorder.stop().await.unwrap();
            ARMED.store(false, Relaxed);
            continue;
        }
        streams::log(format_args!(
            "audio_capture_started utc_us={} ticks={}",
            next,
            start.as_ticks()
        ));
        stack_probe::check("recording");
        loop {
            if !configuration::enabled() || aardwolf::safe_removal::REMOVAL.requested() {
                recorder.stop().await.unwrap();
                ARMED.store(false, Relaxed);
                streams::log(format_args!("audio disabled by RPC; recording closed"));
                break;
            }
            // Keep rollover's filesystem/codec temporaries out of the outer
            // executor/join poll frame, which remains live during every SD call.
            match Phase(recorder.record_next_with_source_timeout(Duration::from_secs(3))).await
            {
                Ok(progress) => {
                    #[cfg(feature = "mono")]
                    defmt::assert!(progress.dropped_samples == 0, "AARDWOLF L4 dropped samples");
                    if let Some(gap) = recorder.take_gap() {
                        streams::log(format_args!("audio_gap {}", gap));
                    }
                    CONSUMED_SAMPLES.fetch_add(progress.pcm_samples as u32, Relaxed);
                    MAX_BACKLOG.fetch_max(progress.backlog_samples as u32, Relaxed);
                    MAX_CODEC_US.fetch_max(progress.codec_elapsed_us as u32, Relaxed);
                    if cfg!(any(feature = "bench-codec", feature = "bench-audio-ui"))
                        && progress.rotated
                        && streams::CLOSED.load(Relaxed) >= BENCH_RECORDING_SEGMENTS
                    {
                        recorder.stop().await.unwrap();
                        finish_bench();
                        return;
                    }
                }
                Err(AudioRecorderError::Storage(streams::RecordError::BenchComplete))
                    if cfg!(any(
                        feature = "bench-gps-cycle",
                        feature = "bench-audio-ui",
                        feature = "bench-codec"
                    )) =>
                {
                    finish_bench();
                    return;
                }
                Err(error) => {
                    defmt::error!("AARDWOLF L4 recorder {}", error);
                    fault::park(match error {
                        AudioRecorderError::Storage(_) => fault::Fault::Storage,
                        _ => fault::Fault::Audio,
                    })
                    .await;
                }
            }
        }
    }
}

async fn removal_aware_wait(deadline: Instant) {
    while Instant::now() < deadline && !aardwolf::safe_removal::REMOVAL.requested() {
        Timer::at(deadline.min(Instant::now() + Duration::from_millis(20))).await;
    }
}

fn finish_bench() {
    #[cfg(feature = "bench-l4-minute")]
    defmt::info!(
        "L4 SD RECORDING writes={} write_blocks={} max_write_blocks={}",
        sd::WRITES
            .load(Relaxed)
            .wrapping_sub(streams::SD_WRITES_AT_START.load(Relaxed)),
        sd::WRITE_BLOCKS
            .load(Relaxed)
            .wrapping_sub(streams::SD_WRITE_BLOCKS_AT_START.load(Relaxed)),
        sd::MAX_WRITE_BLOCKS.load(Relaxed)
    );
    #[cfg(feature = "bench-l4-profile")]
    raylar_stage_profiling::set_running(false);
    #[cfg(any(feature = "bench-l4-32k", feature = "bench-l4-minute"))]
    defmt::info!("L4 BENCH COMPLETE segments={} dma_errors={} dma_rejoins={} dma_silence_frames={} retention_silence_frames={}",
        streams::CLOSED.load(Relaxed), audio::DMA_ERRORS.load(Relaxed), audio::DMA_RECOVERIES.load(Relaxed), audio::DMA_SILENCE_FRAMES.load(Relaxed), RETENTION_SILENCE_FRAMES.load(Relaxed));
    streams::log(format_args!(
        "bench_complete segments={} retention_silence_frames={} local_time={}",
        streams::CLOSED.load(Relaxed),
        RETENTION_SILENCE_FRAMES.load(Relaxed),
        cfg!(feature = "local-time")
    ));
    ARMED.store(false, Relaxed);
    audio::STOP.store(true, Relaxed);
    streams::STOP_LOG.store(true, Relaxed);
}

async fn logging_session(
    mut logging: LoggingService<'static, streams::Syslog, 192, 8, 256>,
) -> streams::Syslog {
    let mut next_heartbeat = Instant::now() + Duration::from_secs(1);
    let mut next_flush = Instant::now() + Duration::from_secs(10);
    let mut heartbeat = 0u32;
    let mut cycle = gnss::CycleCheck::new();
    let mut versions = 0;
    crate::incidents::replay();
    loop {
        if fault::active() {
            if !fault::storage_failed() {
                // Asynchronous latches leave the executor alive long enough
                // to attempt one final drain. Panics use the retained record.
                let _ = logging.drain().await;
                let _ = logging.checkpoint().await;
            }
            core::future::pending::<()>().await;
        }
        let now = Instant::now();
        if now >= next_heartbeat {
            heartbeat += 1;
            cycle.update();
            let current_versions = gnss::VERSIONS.load(Relaxed);
            if current_versions != versions {
                versions = current_versions;
                let identity = gnss::VERSION.lock(|s| s.borrow().clone());
                streams::log(format_args!(
                    "gps_identity_verified count={} {} detected_baud={} uart_profile_verified={}",
                    versions,
                    identity.as_str(),
                    gnss::DETECTED_BAUD.load(Relaxed),
                    gnss::PROFILE_VALID.load(Relaxed)
                ));
            }
            streams::log(format_args!(
                "heartbeat={} published_samples={} consumed_samples={} closed={} backlog_max={} dma_errors={}",
                heartbeat,
                audio::PUBLISHED_SAMPLES.load(Relaxed),
                CONSUMED_SAMPLES.load(Relaxed),
                streams::CLOSED.load(Relaxed),
                MAX_BACKLOG.load(Relaxed),
                audio::DMA_ERRORS.load(Relaxed)
            ));
            if heartbeat % 10 == 0 {
                #[cfg(not(feature = "mono"))]
                streams::log(format_args!("audio_recovery dma_rejoins={} dma_silence_frames={} retention_silence_frames={} policy=silence_all_channels",
                    audio::DMA_RECOVERIES.load(Relaxed),audio::DMA_SILENCE_FRAMES.load(Relaxed),RETENTION_SILENCE_FRAMES.load(Relaxed)));
                let gps = GPS.stats();
                let time = TIME.time_state();
                let location = LOCATION.state();
                streams::log(format_args!(
                    "gps state={:?} pps={} fixes={} rx={} uart_errors={} frame_errors={}",
                    gps.operating_state,
                    gps.num_pps_events,
                    gps.num_fixes,
                    gnss::RX_BYTES.load(Relaxed),
                    gnss::UART_ERRORS.load(Relaxed),
                    gnss::FRAME_ERRORS.load(Relaxed)
                ));
                streams::log(format_args!("time accepted={} rejected={} cal_samples={} locked={} ppb={} residual={:?} uncertainty={} gate={}",time.accepted_anchors,time.rejected_anchors,time.frequency_calibration_samples,time.frequency_calibration_locked,time.calibrated_frequency_error_ppb,time.last_anchor_residual_us,time.uncertainty_us,time.pps_reacquisition_active));
                streams::log(format_args!(
                    "location valid={} lat_e7={} lon_e7={} satellites={:?}",
                    location.valid,
                    location.latitude.degrees_e7,
                    location.longitude.degrees_e7,
                    location.satellites
                ));
                defmt::info!("AARDWOLF L4 health seconds={} closed={} gps={} pps={} anchors={} rejected={} cal_samples={} locked={} ppb={} gate={} backlog={} append_us={} log_bytes={}",heartbeat,streams::CLOSED.load(Relaxed),gps.operating_state,gps.num_pps_events,time.accepted_anchors,time.rejected_anchors,time.frequency_calibration_samples,time.frequency_calibration_locked,time.calibrated_frequency_error_ppb,time.pps_reacquisition_active,MAX_BACKLOG.load(Relaxed),streams::MAX_APPEND_US.load(Relaxed),logging.stats().bytes_written);
                stack_probe::check("running");
            }
            next_heartbeat += Duration::from_secs(1);
        }
        if let Err(error) = logging.drain().await {
            defmt::error!(
                "L4 syslog drain failed heartbeat={} accepted_bytes={} error={}",
                heartbeat,
                logging.stats().bytes_written,
                error
            );
            fault::park(fault::Fault::Storage).await;
        }
        if now >= next_flush {
            if let Err(error) = logging.checkpoint().await {
                defmt::error!(
                    "L4 syslog checkpoint failed heartbeat={} accepted_bytes={} error={}",
                    heartbeat,
                    logging.stats().bytes_written,
                    error
                );
                fault::park(fault::Fault::Storage).await;
            }
            crate::incidents::checkpointed();
            next_flush += Duration::from_secs(10);
        }
        if streams::STOP_LOG.load(Relaxed)
            || (aardwolf::safe_removal::REMOVAL.requested()
                && aardwolf::safe_removal::REMOVAL.audio_is_closed())
        {
            break;
        }
        Timer::after_millis(20).await;
    }
    if let Err(error) = logging.drain().await {
        defmt::error!("L4 final syslog drain failed: {}", error);
        fault::park(fault::Fault::Storage).await;
    }
    if let Err(error) = logging.flush().await {
        defmt::error!("L4 final syslog flush failed: {}", error);
        fault::park(fault::Fault::Storage).await;
    }
    let stats = logging.stats();
    #[cfg(feature = "bench-l4-minute")]
    defmt::info!(
        "L4 BENCH LOG FINAL dropped={} truncated={} failures={} queue_depth={}",
        stats.dropped_messages,
        stats.truncated_messages,
        stats.write_failures,
        stats.queue_depth
    );
    defmt::assert!(
        stats.dropped_messages == 0
            && stats.truncated_messages == 0
            && stats.write_failures == 0
            && stats.queue_depth == 0
    );
    let syslog = logging.into_sink();
    if let Err(error) = sd::observe(
        "syslog.finish",
        true,
        streams::STORAGE
            .lock()
            .await
            .as_mut()
            .unwrap()
            .finish(syslog.stream),
    )
    .await
    {
        defmt::error!("L4 syslog finish failed: {}", error);
        fault::park(fault::Fault::Storage).await;
    }
    streams::LOG_OPEN.store(false, Relaxed);
    streams::closed();
    if aardwolf::safe_removal::REMOVAL.requested() {
        // The exFAT unmount consumes the filesystem only after all handles close.
        let _device = Phase(setup::unmount()).await;
        sd::WRITE_ALLOWED.store(false, Relaxed);
        aardwolf::safe_removal::REMOVAL.ready();
        defmt::info!("SD SAFE ready: audio and syslog closed, filesystem unmounted");
        core::future::pending::<()>().await;
    }
    syslog
}
