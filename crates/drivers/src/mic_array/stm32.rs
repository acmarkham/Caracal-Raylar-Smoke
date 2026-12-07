//! STM32U595 MDF1/GPDMA implementation.

use core::future::Future;
use core::marker::PhantomPinned;
use core::pin::{pin, Pin};
use core::ptr;
use core::sync::atomic::{fence, AtomicU32, Ordering};

use embassy_futures::select::{select, Either};
use embassy_stm32::dma::linked_list::{RunMode, Table};
use embassy_stm32::dma::{Channel, Dir, ReadableRingBuffer, TransferOptions};
use embassy_stm32::gpio::{AfType, AnyPin, Flex, OutputType, Pull, Speed};
use embassy_stm32::pac::{self, rcc::vals::Mdfsel};
use embassy_stm32::peripherals::{PB8, PC2, PD3, PD6, PE4, PE7};
use embassy_stm32::Peri;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer, TICK_HZ};

use super::stm32_config::*;
use super::{
    cic_output_bits, BitDepth, CaptureState, Decimation, Error, MdfKernelClock, MicrophoneConfig,
    MicrophoneMode, MicrophoneResources, ReshapeFilter, SamplePacking, SincFilter,
};

struct InterruptTimestamp {
    version: AtomicU32,
    low: AtomicU32,
    high: AtomicU32,
    count: AtomicU32,
}

impl InterruptTimestamp {
    const fn new() -> Self {
        Self {
            version: AtomicU32::new(0),
            low: AtomicU32::new(0),
            high: AtomicU32::new(0),
            count: AtomicU32::new(0),
        }
    }

    fn write(&self, value: u64, completions: u32) {
        self.version.fetch_add(1, Ordering::SeqCst);
        self.low.store(value as u32, Ordering::SeqCst);
        self.high.store((value >> 32) as u32, Ordering::SeqCst);
        self.count.fetch_add(completions, Ordering::SeqCst);
        self.version.fetch_add(1, Ordering::SeqCst);
    }

    fn read(&self) -> u64 {
        loop {
            let before = self.version.load(Ordering::SeqCst);
            if before & 1 != 0 {
                continue;
            }
            let low = self.low.load(Ordering::SeqCst);
            let high = self.high.load(Ordering::SeqCst);
            let after = self.version.load(Ordering::SeqCst);
            if before == after {
                return (u64::from(high) << 32) | u64::from(low);
            }
        }
    }

    fn count(&self) -> u32 {
        self.count.load(Ordering::SeqCst)
    }
}

static DMA0_INTERRUPT_TICKS: InterruptTimestamp = InterruptTimestamp::new();
static DMA5_INTERRUPT_TICKS: InterruptTimestamp = InterruptTimestamp::new();
static DMA0_COMPLETION: Signal<CriticalSectionRawMutex, ()> = Signal::new();
static ARRAY_COMPLETION: Signal<CriticalSectionRawMutex, ()> = Signal::new();
static ARRAY_COUNTS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

/// Owns the mono GPDMA channel and its circular descriptors. The table must
/// stay at a fixed address for as long as GPDMA follows its linked-list links.
struct MonoDmaTransfer<'d> {
    _channel: Channel<'d>,
    table: Table<2>,
    _pin: PhantomPinned,
}

impl<'d> MonoDmaTransfer<'d> {
    unsafe fn new(channel: Channel<'d>, buffer: &'static mut [u32]) -> Self {
        let table = unsafe {
            Table::<2>::new_ping_pong(
                DMA_REQUESTS[0],
                dfltdr_ptr(0),
                buffer,
                Dir::PeripheralToMemory,
            )
        };
        Self {
            _channel: channel,
            table,
            _pin: PhantomPinned,
        }
    }

    /// Configure channel 0 after `self` has been pinned, so LBAR and all
    /// circular next-item addresses refer to their permanent locations.
    unsafe fn start(self: Pin<&mut Self>) {
        let this = unsafe { self.get_unchecked_mut() };
        let channel = pac::GPDMA1.ch(0);
        let options = TransferOptions::default();

        // Linking stores addresses relative to the table's current location,
        // so it must happen only after the owner has reached its pinned home.
        this.table.link(RunMode::Circular);
        fence(Ordering::SeqCst);
        channel.cr().write(|w| w.set_reset(true));
        channel.fcr().write(|w| {
            w.set_dtef(true);
            w.set_htf(true);
            w.set_suspf(true);
            w.set_tcf(true);
            w.set_tof(true);
            w.set_ulef(true);
            w.set_usef(true);
        });
        channel
            .lbar()
            .write(|register| register.set_lba(this.table.base_address()));
        channel.br1().write(|register| register.set_bndt(0));
        channel.llr().write(|register| {
            register.set_ut1(true);
            register.set_ut2(true);
            register.set_ub1(true);
            register.set_usa(true);
            register.set_uda(true);
            register.set_ull(true);
            register.set_la(this.table.offset_address(0) >> 2);
        });
        channel.tr3().write(|_| {});
        channel.cr().write(|register| {
            register.set_prio(options.priority.into());
            register.set_htie(options.half_transfer_ir);
            register.set_tcie(options.complete_transfer_ir);
            register.set_useie(true);
            register.set_uleie(true);
            register.set_dteie(true);
            register.set_suspie(true);
        });
        channel.cr().modify(|register| register.set_en(true));
    }
}

impl Drop for MonoDmaTransfer<'_> {
    fn drop(&mut self) {
        pac::GPDMA1
            .ch(0)
            .cr()
            .modify(|register| register.set_reset(true));
    }
}

/// Put this handler BEFORE Embassy's DMA channel 0 handler in `bind_interrupts!`.
pub struct Dma0TimestampHandler;

impl
    embassy_stm32::interrupt::typelevel::Handler<
        embassy_stm32::interrupt::typelevel::GPDMA1_CHANNEL0,
    > for Dma0TimestampHandler
{
    unsafe fn on_interrupt() {
        let completions = dma_completions(0);
        if completions != 0 {
            DMA0_INTERRUPT_TICKS.write(Instant::now().as_ticks(), completions);
            DMA0_COMPLETION.signal(());
        }
    }
}

/// Put this handler BEFORE Embassy's DMA channel 5 handler in `bind_interrupts!`.
pub struct Dma5TimestampHandler;

impl
    embassy_stm32::interrupt::typelevel::Handler<
        embassy_stm32::interrupt::typelevel::GPDMA1_CHANNEL5,
    > for Dma5TimestampHandler
{
    unsafe fn on_interrupt() {
        let completions = dma_completions(5);
        if completions != 0 {
            DMA5_INTERRUPT_TICKS.write(Instant::now().as_ticks(), completions);
            ARRAY_COMPLETION.signal(());
        }
    }
}

// These handlers observe flags before Embassy clears them. Every physical
// channel therefore contributes to the coherent-frame admission check.
macro_rules! array_timestamp_handler {
    ($name:ident, $irq:ident, $channel:expr) => {
        pub struct $name;
        impl embassy_stm32::interrupt::typelevel::Handler<embassy_stm32::interrupt::typelevel::$irq>
            for $name
        {
            unsafe fn on_interrupt() {
                let completions = dma_completions($channel);
                if completions != 0 {
                    ARRAY_COUNTS[$channel - 1].fetch_add(completions, Ordering::SeqCst);
                }
            }
        }
    };
}
array_timestamp_handler!(Dma1TimestampHandler, GPDMA1_CHANNEL1, 1);
array_timestamp_handler!(Dma2TimestampHandler, GPDMA1_CHANNEL2, 2);
array_timestamp_handler!(Dma3TimestampHandler, GPDMA1_CHANNEL3, 3);
array_timestamp_handler!(Dma4TimestampHandler, GPDMA1_CHANNEL4, 4);

fn dma_completions(index: usize) -> u32 {
    let channel = pac::GPDMA1.ch(index);
    let status = channel.sr().read();
    let enabled = channel.cr().read();
    // A disabled half-transfer flag can latch midway through each linked-list
    // item. Count only enabled notifications; each item is one published half.
    u32::from(status.htf() && enabled.htie()) + u32::from(status.tcf() && enabled.tcie())
}

fn array_counts() -> [u32; 6] {
    [
        DMA0_INTERRUPT_TICKS.count(),
        ARRAY_COUNTS[0].load(Ordering::SeqCst),
        ARRAY_COUNTS[1].load(Ordering::SeqCst),
        ARRAY_COUNTS[2].load(Ordering::SeqCst),
        ARRAY_COUNTS[3].load(Ordering::SeqCst),
        DMA5_INTERRUPT_TICKS.count(),
    ]
}

pub struct Pins<'d> {
    pub cck0: Peri<'d, PB8>,
    pub sd0: Peri<'d, PD3>,
    pub cck1: Peri<'d, PC2>,
    pub sd1: Peri<'d, PD6>,
    pub sd2: Peri<'d, PE7>,
    pub sd3: Peri<'d, PE4>,
}

/// Pins required by a mono capture. Unlike [`Pins`], this resource does not
/// require the unused MDF interfaces to be configured or owned by the driver.
pub struct MonoPins<'d> {
    pub cck0: Peri<'d, PB8>,
    pub sd0: Peri<'d, PD3>,
}

pub struct DmaChannels<'d> {
    pub ch0: Channel<'d>,
    pub ch1: Channel<'d>,
    pub ch2: Channel<'d>,
    pub ch3: Channel<'d>,
    pub ch4: Channel<'d>,
    pub ch5: Channel<'d>,
}

/// DMA-backed microphone driver for one MDF filter.
///
/// Mono capture deliberately has a separate type so callers cannot
/// accidentally create or bind the five unused DMA channels.
pub struct Stm32MonoMicrophoneDriver<
    'd,
    const BUFFER: usize,
    const WATCHERS: usize = { super::DEFAULT_WATCHERS },
> {
    pins: MonoPins<'d>,
    dma: Channel<'d>,
    resources: &'static MicrophoneResources<BUFFER, WATCHERS>,
    config: ResolvedConfig,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct ResolvedConfig {
    pub requested: MicrophoneConfig,
    /// CIC decimation (MCICD + 1), before optional reshape filtering.
    pub decimation: u16,
    pub total_decimation: u16,
    pub cic_output_bits: u8,
    pub microphone_clock_hz: u32,
    pub actual_sample_rate_hz: u32,
    pub clock_divider: u16,
    pub processing_divider: u8,
    pub output_clock_divider: u8,
}

pub struct Stm32MicrophoneDriver<
    'd,
    const BUFFER: usize,
    const WATCHERS: usize = { super::DEFAULT_WATCHERS },
> {
    pins: Pins<'d>,
    dma: DmaChannels<'d>,
    resources: &'static MicrophoneResources<BUFFER, WATCHERS>,
    config: ResolvedConfig,
}

impl<'d, const BUFFER: usize, const WATCHERS: usize> Stm32MicrophoneDriver<'d, BUFFER, WATCHERS> {
    pub fn new(
        pins: Pins<'d>,
        dma: DmaChannels<'d>,
        resources: &'static MicrophoneResources<BUFFER, WATCHERS>,
        config: MicrophoneConfig,
    ) -> Result<Self, Error> {
        if BUFFER < 2 || BUFFER % 2 != 0 {
            return Err(Error::InvalidBufferSize);
        }
        let config = resolve_config(config)?;
        resources
            .configuration
            .sender()
            .send(Some(config.requested));
        Ok(Self {
            pins,
            dma,
            resources,
            config,
        })
    }

    pub const fn resolved_config(&self) -> ResolvedConfig {
        self.config
    }

    /// Runs a finite mono-then-hexaphonic capture while discarding samples.
    ///
    /// This is intended for peripheral power profiling: channel 0 and CCK0
    /// run during `mono_duration`, then all six filters, DMA channels and both
    /// microphone clocks run during `hex_duration`. `before_hex_measurement`
    /// runs after the six-channel hardware is active, allowing a caller to
    /// emit an out-of-band state marker before the timed measurement begins.
    /// MDF, GPDMA and all microphone pins are shut down before this returns.
    pub async fn run_staged_discarding<F, Fut>(
        self,
        mono_duration: Duration,
        before_hex_measurement: F,
        hex_duration: Duration,
    ) where
        F: FnOnce() -> Fut,
        Fut: Future<Output = ()>,
    {
        let Self {
            pins,
            dma,
            resources,
            config,
        } = self;
        let mut configured_pins = configure_staged_pins(pins);

        let half = BUFFER / 2;
        let buffers = resources.buffers.get().cast::<[u32; BUFFER]>();
        let mut mic1 = make_ring(dma.ch0, 0, unsafe { &mut *buffers.add(0) });
        let mut mic2 = make_ring(dma.ch1, 1, unsafe { &mut *buffers.add(1) });
        let mut mic3 = make_ring(dma.ch2, 2, unsafe { &mut *buffers.add(2) });
        let mut mic4 = make_ring(dma.ch3, 3, unsafe { &mut *buffers.add(3) });
        let mut mic5 = make_ring(dma.ch4, 4, unsafe { &mut *buffers.add(4) });
        let mut mic6 = make_ring(dma.ch5, 5, unsafe { &mut *buffers.add(5) });

        mic1.set_alignment(half);
        mic2.set_alignment(half);
        mic3.set_alignment(half);
        mic4.set_alignment(half);
        mic5.set_alignment(half);
        mic6.set_alignment(half);

        let mut mono_config = config;
        mono_config.requested.mode = MicrophoneMode::Mono;
        configure_mdf(mono_config);
        mic1.start();
        enable_filters(MicrophoneMode::Mono);
        Timer::after(mono_duration).await;

        disable_filters();
        configure_mdf(config);
        mic2.start();
        mic3.start();
        mic4.start();
        mic5.start();
        mic6.start();
        enable_filters(MicrophoneMode::Hexaphonic);
        before_hex_measurement().await;
        Timer::after(hex_duration).await;

        disable_filters();
        mic1.request_reset();
        mic2.request_reset();
        mic3.request_reset();
        mic4.request_reset();
        mic5.request_reset();
        mic6.request_reset();
        drop((mic1, mic2, mic3, mic4, mic5, mic6));
        pac::RCC.ahb1enr().modify(|w| w.set_mdf1en(false));
        for pin in &mut configured_pins {
            pin.set_as_analog();
        }
        resources.state.sender().send(CaptureState::default());
    }

    /// Captures one complete DMA half from every active microphone without sample copies.
    pub async fn run(mut self) -> ! {
        configure_pins(self.pins);
        let buffers = self.resources.buffers.get().cast::<[u32; BUFFER]>();
        // The array owns the six DMA descriptor tables in their final positions.
        let mut rings = [
            make_ring(self.dma.ch0, 0, unsafe { &mut *buffers.add(0) }),
            make_ring(self.dma.ch1, 1, unsafe { &mut *buffers.add(1) }),
            make_ring(self.dma.ch2, 2, unsafe { &mut *buffers.add(2) }),
            make_ring(self.dma.ch3, 3, unsafe { &mut *buffers.add(3) }),
            make_ring(self.dma.ch4, 4, unsafe { &mut *buffers.add(4) }),
            make_ring(self.dma.ch5, 5, unsafe { &mut *buffers.add(5) }),
        ];
        let mut count = self.config.requested.mode.channel_count();
        let publisher = self.resources.state.sender();
        let mut enabled = self
            .resources
            .enabled
            .receiver()
            .expect("one capture controller");
        let mut running = false;
        let mut started_at_ticks = 0;
        let mut previous_completion_ticks = 0;
        let mut sequence = 0u64;
        let mut previous = [0; 6];
        loop {
            if !self.resources.enabled.try_get().unwrap_or(true) {
                if running {
                    disable_filters();
                    write(MDF_CKGCR, 0);
                    for index in 0..count {
                        pac::GPDMA1.ch(index).cr().modify(|w| w.set_reset(true));
                    }
                    publisher.send(CaptureState::default());
                    running = false;
                }
                enabled.changed().await;
                continue;
            }
            if !running {
                if let Some(requested) = self.resources.configuration.try_get().flatten() {
                    self.config =
                        resolve_config(requested).expect("validated microphone configuration");
                }
                count = self.config.requested.mode.channel_count();
                configure_mdf(self.config);
                for ring in &mut rings[..count] {
                    ring.start();
                }
                let _ = DMA0_COMPLETION.try_take();
                let _ = ARRAY_COMPLETION.try_take();
                previous = array_counts();
                started_at_ticks = Instant::now().as_ticks();
                previous_completion_ticks = started_at_ticks;
                sequence = 0;
                enable_filters(self.config.requested.mode);
                publisher.send(CaptureState {
                    running: true,
                    started_at_ticks,
                    channel_count: count as u8,
                    ..CaptureState::default()
                });
                running = true;
            }
            let completion = if count == 1 {
                &DMA0_COMPLETION
            } else {
                &ARRAY_COMPLETION
            };
            if let Either::First(_) = select(enabled.changed(), completion.wait()).await {
                continue;
            }
            let _capture_profile =
                raylar_stage_profiling::Span::new(raylar_stage_profiling::Stage::CaptureCheck);
            let counts = array_counts();
            let completed_at_ticks = if count == 1 {
                DMA0_INTERRUPT_TICKS.read()
            } else {
                DMA5_INTERRUPT_TICKS.read()
            };
            let mut valid = true;
            let mut reasons = 0u8;
            let mut dma_deltas = [0; 6];
            let mut status = 0;
            let half_ticks =
                (BUFFER as u64 / 2 * TICK_HZ) / u64::from(self.config.actual_sample_rate_hz);
            let expected_ticks =
                started_at_ticks.saturating_add((sequence + 1).saturating_mul(half_ticks));
            // Sticky DMA flags cannot count arbitrarily many events while an
            // IRQ is masked. The capture clock also detects a collapsed loss.
            let clock_error_ticks = if completed_at_ticks >= expected_ticks {
                (completed_at_ticks - expected_ticks).min(i64::MAX as u64) as i64
            } else {
                -((expected_ticks - completed_at_ticks).min(i64::MAX as u64) as i64)
            };
            if !super::completion_on_time(previous_completion_ticks, completed_at_ticks, half_ticks)
            {
                reasons |= 1;
                valid = false;
            }
            for index in 0..count {
                dma_deltas[index] = counts[index].wrapping_sub(previous[index]);
                if dma_deltas[index] != 1 {
                    reasons |= 2;
                    valid = false;
                }
                let current = filter_status(index);
                // SATF/CKABF are W1C. Publish this interval's evidence without
                // keeping microphone-startup transients latched forever.
                write(register(MDF_DFLTISR0, index), current & (SATF | CKABF));
                status |= current;
                // CKAB flags belong to the serial interfaces; only 0..3 are
                // connected in the six-filter mapping. Keep them diagnostic.
                // Actual data admission requires all six independent DMA advances.
                if current & (DOVRF | RFOVRF) != 0 {
                    reasons |= 4;
                    valid = false;
                }
            }
            previous = counts;
            if valid {
                previous_completion_ticks = completed_at_ticks;
                sequence += 1;
                fence(Ordering::Acquire);
                publisher.send(CaptureState {
                    running: true,
                    sequence,
                    half: ((sequence - 1) & 1) as u8,
                    started_at_ticks,
                    completed_at_ticks,
                    clock_error_ticks,
                    channel_count: count as u8,
                    dma_interrupt_count: counts[count - 1],
                    filter_status: status,
                    error: None,
                });
            } else {
                self.resources.report_fault(super::CaptureFault {
                    count: 0,
                    reasons,
                    dma_deltas,
                    filter_status: status,
                    completed_at_ticks,
                    interval_ticks: completed_at_ticks.saturating_sub(previous_completion_ticks),
                    clock_error_ticks,
                });
                #[cfg(feature = "defmt")]
                defmt::warn!(
                    "array capture discontinuity counts={:?} status={=u32:#010x} reasons={} deltas={:?} interval_ticks={} expected_half_ticks={}",
                    counts,
                    status, reasons, dma_deltas,
                    completed_at_ticks.saturating_sub(previous_completion_ticks), half_ticks
                );
                publisher.send(CaptureState {
                    running: true,
                    sequence,
                    started_at_ticks,
                    completed_at_ticks,
                    clock_error_ticks,
                    channel_count: count as u8,
                    dma_interrupt_count: counts[count - 1],
                    filter_status: status,
                    error: Some(Error::Dma),
                    ..CaptureState::default()
                });
                disable_filters();
                write(MDF_CKGCR, 0);
                for index in 0..count {
                    pac::GPDMA1.ch(index).cr().modify(|w| w.set_reset(true));
                }
                running = false;
            }
        }
    }
}

impl<'d, const BUFFER: usize, const WATCHERS: usize>
    Stm32MonoMicrophoneDriver<'d, BUFFER, WATCHERS>
{
    pub fn new(
        pins: MonoPins<'d>,
        dma: Channel<'d>,
        resources: &'static MicrophoneResources<BUFFER, WATCHERS>,
        config: MicrophoneConfig,
    ) -> Result<Self, Error> {
        if BUFFER < 2 || BUFFER % 2 != 0 {
            return Err(Error::InvalidBufferSize);
        }
        if config.mode != MicrophoneMode::Mono {
            return Err(Error::InvalidBufferSize);
        }
        let config = resolve_config(config)?;
        resources
            .configuration
            .sender()
            .send(Some(config.requested));
        Ok(Self {
            pins,
            dma,
            resources,
            config,
        })
    }

    pub const fn resolved_config(&self) -> ResolvedConfig {
        self.config
    }

    pub async fn run(self) -> ! {
        let Self {
            pins,
            dma,
            resources,
            mut config,
        } = self;
        configure_mono_pins(pins);
        let mut enabled = resources.enabled.receiver().expect("sole microphone owner");

        let half = BUFFER / 2;
        let buffers = resources.buffers.get().cast::<[u32; BUFFER]>();
        let dma_buffer = unsafe { &mut *buffers.add(0) };
        // Consumers already read the completed half directly from this DMA
        // buffer. Waiting through ReadableRingBuffer::read_exact copied all
        // 1,600 samples into an otherwise-unused sync buffer on every IRQ.
        let mut transfer = pin!(unsafe { MonoDmaTransfer::new(dma, dma_buffer) });
        let mut started_at_ticks = Instant::now().as_ticks();
        let mut running = false;
        #[cfg(feature = "defmt")]
        defmt::info!(
            "mono microphone DMA started: requested={}Hz actual={}Hz clock={}Hz decimation={} total_decimation={} buffer_samples={} half_samples={} buffer_bytes={} half_bytes={}",
            config.requested.sample_rate.hz(),
            config.actual_sample_rate_hz,
            config.microphone_clock_hz,
            config.decimation,
            config.total_decimation,
            BUFFER,
            half,
            BUFFER * core::mem::size_of::<u32>(),
            half * core::mem::size_of::<u32>(),
        );
        let publisher = resources.state.sender();
        let mut sequence = 0u64;
        let mut previous_interrupt_count = DMA0_INTERRUPT_TICKS.count();
        #[cfg(feature = "defmt")]
        let mut dma_error_count = 0u32;
        loop {
            if !resources.enabled.try_get().unwrap_or(true) {
                if running {
                    disable_filters();
                    write(MDF_CKGCR, 0);
                    pac::GPDMA1.ch(0).cr().modify(|w| w.set_reset(true));
                    publisher.send(CaptureState::default());
                    running = false;
                }
                enabled.changed().await;
                continue;
            }
            if !running {
                if let Some(requested) = resources.configuration.try_get().flatten() {
                    config = resolve_config(requested).expect("validated microphone configuration");
                }
                configure_mdf(config);
                let _ = DMA0_COMPLETION.try_take();
                unsafe { transfer.as_mut().start() };
                started_at_ticks = Instant::now().as_ticks();
                previous_interrupt_count = DMA0_INTERRUPT_TICKS.count();
                sequence = 0;
                enable_filters(MicrophoneMode::Mono);
                publisher.send(CaptureState {
                    running: true,
                    started_at_ticks,
                    channel_count: 1,
                    ..CaptureState::default()
                });
                running = true;
            }
            if let Either::First(_) = select(enabled.changed(), DMA0_COMPLETION.wait()).await {
                continue;
            }
            let completed_at_ticks = DMA0_INTERRUPT_TICKS.read();
            let dma_interrupt_count = DMA0_INTERRUPT_TICKS.count();
            let interrupt_delta = dma_interrupt_count.wrapping_sub(previous_interrupt_count);
            previous_interrupt_count = dma_interrupt_count;
            let filter_status = filter_status(0);
            write(register(MDF_DFLTISR0, 0), filter_status & (SATF | CKABF));
            match interrupt_delta {
                1 => {
                    sequence = sequence.wrapping_add(1);
                    fence(Ordering::Acquire);
                    publisher.send(CaptureState {
                        running: true,
                        sequence,
                        half: ((sequence - 1) & 1) as u8,
                        started_at_ticks,
                        completed_at_ticks,
                        channel_count: 1,
                        dma_interrupt_count,
                        filter_status,
                        error: None,
                        clock_error_ticks: 0,
                    });
                }
                missed => {
                    #[cfg(feature = "defmt")]
                    {
                        dma_error_count = dma_error_count.wrapping_add(1);
                        let now_ticks = Instant::now().as_ticks();
                        let irq_age_ticks = now_ticks.saturating_sub(completed_at_ticks);
                        let expected_half_ticks =
                            (half as u64 * TICK_HZ) / u64::from(config.actual_sample_rate_hz);
                        defmt::warn!(
                            "mono microphone DMA notification gap: interrupt_delta={} missed={} count={} sequence={} half={} buffer_samples={} half_samples={} buffer_bytes={} half_bytes={} last_irq_ticks={} now_ticks={} irq_age_ticks={} expected_half_ticks={}",
                            missed,
                            missed.saturating_sub(1),
                            dma_error_count,
                            sequence,
                            (sequence & 1) as u8,
                            BUFFER,
                            half,
                            BUFFER * core::mem::size_of::<u32>(),
                            half * core::mem::size_of::<u32>(),
                            completed_at_ticks,
                            now_ticks,
                            irq_age_ticks,
                            expected_half_ticks,
                        );
                        defmt::warn!(
                            "mono microphone MDF status: irq_count={} status={=u32:#010x} doverr={} sat={} ckab={} rfovr={}",
                            dma_interrupt_count,
                            filter_status,
                            (filter_status & DOVRF) != 0,
                            (filter_status & SATF) != 0,
                            (filter_status & CKABF) != 0,
                            (filter_status & RFOVRF) != 0,
                        );
                    }
                    publisher.send(CaptureState {
                        running: true,
                        sequence,
                        half: (sequence & 1) as u8,
                        started_at_ticks,
                        completed_at_ticks,
                        channel_count: 1,
                        dma_interrupt_count,
                        filter_status,
                        error: Some(Error::Dma),
                        clock_error_ticks: 0,
                    });
                }
            }
        }
    }
}

fn make_ring<'d, const BUFFER: usize>(
    channel: Channel<'d>,
    index: usize,
    buffer: &'static mut [u32; BUFFER],
) -> ReadableRingBuffer<'d, u32> {
    unsafe {
        ReadableRingBuffer::new(
            channel,
            DMA_REQUESTS[index],
            dfltdr_ptr(index),
            buffer,
            TransferOptions::default(),
        )
    }
}

pub fn resolve_config(config: MicrophoneConfig) -> Result<ResolvedConfig, Error> {
    if config.bit_depth == BitDepth::Bits24 && config.sample_packing == SamplePacking::Bits16 {
        return Err(Error::InvalidSamplePacking);
    }

    let decimation = match config.decimation {
        Decimation::Auto => auto_decimation(config)?,
        Decimation::Ratio(value) if (2..=512).contains(&value) => value,
        Decimation::Ratio(_) => return Err(Error::InvalidDecimation),
    };
    let output_bits = cic_output_bits(config.sinc_filter, decimation);
    // These scaled reference configurations deliberately exceed the
    // conservative unscaled 26-bit CIC-width limit. Their -26.6 dB CIC scale
    // brings the value presented to the remaining filter stages back in range.
    let validated_reference = config.sinc_filter == SincFilter::Sinc4
        && decimation == 192
        && config.reshape_filter == ReshapeFilter::Bypass
        && config.cic_scale == super::CicScale::DbMinus26_6;
    let validated_hiperf_reference = config.kernel_clock == MdfKernelClock::Pll3Q96Mhz
        && config.sinc_filter == SincFilter::Sinc5
        && decimation == 50
        && config.reshape_filter == ReshapeFilter::DecimateBy4
        && config.cic_scale == super::CicScale::DbMinus26_6;
    if (decimation > config.sinc_filter.max_pdm_decimation() || output_bits > 26)
        && !validated_reference
        && !validated_hiperf_reference
    {
        return Err(Error::CicOutputTooWide);
    }

    let total_decimation = decimation * config.reshape_filter.decimation();
    let wanted_clock = config.sample_rate.hz() * u32::from(total_decimation);
    let kernel_clock_hz = config.kernel_clock.hz();
    let divider = ((kernel_clock_hz + wanted_clock) / (wanted_clock * 2)).clamp(1, 256);
    let microphone_clock_hz = kernel_clock_hz / (2 * divider);
    let (processing_divider, output_clock_divider) =
        super::mdf_clock_dividers((2 * divider) as u16).ok_or(Error::MicrophoneClockOutOfRange)?;
    if !valid_operating_clock(microphone_clock_hz) {
        return Err(Error::MicrophoneClockOutOfRange);
    }

    Ok(ResolvedConfig {
        requested: config,
        decimation,
        total_decimation,
        cic_output_bits: output_bits,
        microphone_clock_hz,
        actual_sample_rate_hz: microphone_clock_hz / u32::from(total_decimation),
        clock_divider: divider as u16,
        processing_divider,
        output_clock_divider,
    })
}

fn auto_decimation(config: MicrophoneConfig) -> Result<u16, Error> {
    let reshape = u32::from(config.reshape_filter.decimation());
    let kernel_clock_hz = config.kernel_clock.hz();
    let mut decimation = config.sinc_filter.max_pdm_decimation();
    while decimation >= 2 {
        let wanted = config.sample_rate.hz() * u32::from(decimation) * reshape;
        let divider = ((kernel_clock_hz + wanted) / (wanted * 2)).clamp(1, 256);
        let clock = kernel_clock_hz / (2 * divider);
        if valid_operating_clock(clock) {
            return Ok(decimation);
        }
        decimation -= 1;
    }
    Err(Error::MicrophoneClockOutOfRange)
}

fn valid_operating_clock(hz: u32) -> bool {
    matches!(hz, 380_000..=640_000 | 730_000..=1_020_000 | 1_170_000..=1_700_000 |
        1_900_000..=2_600_000 | 2_900_000..=3_400_000)
}

impl<const BUFFER: usize, const WATCHERS: usize> MicrophoneResources<BUFFER, WATCHERS> {
    /// For a driver owning the complete array wiring and all six DMA channels.
    /// Unlike the mono-only driver, that owner can switch hardware lane count.
    pub fn configure_array_stopped(&self, config: MicrophoneConfig) -> Result<(), Error> {
        resolve_config(config)?;
        if !self.is_stopped() {
            return Err(Error::Busy);
        }
        self.configuration.sender().send(Some(config));
        Ok(())
    }

    /// Queue an already validated format for the next capture epoch. The DMA
    /// owner applies it before restarting filters; channel wiring cannot change.
    pub fn configure_stopped(&self, config: MicrophoneConfig) -> Result<(), Error> {
        resolve_config(config)?;
        if !self.is_stopped() {
            return Err(Error::Busy);
        }
        if self
            .configuration
            .try_get()
            .flatten()
            .is_some_and(|old| old.mode != config.mode)
        {
            return Err(Error::InvalidSamplePacking);
        }
        self.configuration.sender().send(Some(config));
        Ok(())
    }
}

fn configure_pins(pins: Pins<'_>) {
    let mut cck0 = Flex::new(pins.cck0);
    cck0.set_as_af_unchecked(5, AfType::output(OutputType::PushPull, Speed::VeryHigh));
    core::mem::forget(cck0);
    let mut sd0 = Flex::new(pins.sd0);
    sd0.set_as_af_unchecked(6, AfType::input(Pull::None));
    core::mem::forget(sd0);
    let mut cck1 = Flex::new(pins.cck1);
    cck1.set_as_af_unchecked(6, AfType::output(OutputType::PushPull, Speed::VeryHigh));
    core::mem::forget(cck1);
    for pin in [
        pins.sd1.into::<AnyPin>(),
        pins.sd2.into::<AnyPin>(),
        pins.sd3.into::<AnyPin>(),
    ] {
        let mut pin = Flex::new(pin);
        pin.set_as_af_unchecked(6, AfType::input(Pull::None));
        core::mem::forget(pin);
    }
}

fn configure_staged_pins(pins: Pins<'_>) -> [Flex<'_>; 6] {
    let mut pins = [
        Flex::new(pins.cck0.into::<AnyPin>()),
        Flex::new(pins.sd0.into::<AnyPin>()),
        Flex::new(pins.cck1.into::<AnyPin>()),
        Flex::new(pins.sd1.into::<AnyPin>()),
        Flex::new(pins.sd2.into::<AnyPin>()),
        Flex::new(pins.sd3.into::<AnyPin>()),
    ];
    pins[0].set_as_af_unchecked(5, AfType::output(OutputType::PushPull, Speed::VeryHigh));
    pins[1].set_as_af_unchecked(6, AfType::input(Pull::None));
    pins[2].set_as_af_unchecked(6, AfType::output(OutputType::PushPull, Speed::VeryHigh));
    for pin in &mut pins[3..] {
        pin.set_as_af_unchecked(6, AfType::input(Pull::None));
    }
    pins
}

fn configure_mono_pins(pins: MonoPins<'_>) {
    let mut cck0 = Flex::new(pins.cck0);
    cck0.set_as_af_unchecked(5, AfType::output(OutputType::PushPull, Speed::VeryHigh));
    core::mem::forget(cck0);
    let mut sd0 = Flex::new(pins.sd0);
    sd0.set_as_af_unchecked(6, AfType::input(Pull::None));
    core::mem::forget(sd0);
}

fn configure_mdf(config: ResolvedConfig) {
    let rcc = pac::RCC;
    let kernel_clock = match config.requested.kernel_clock {
        MdfKernelClock::Hclk80Mhz => Mdfsel::HCLK1,
        MdfKernelClock::Pll3Q96Mhz => Mdfsel::PLL3_Q,
    };
    rcc.ccipr2().modify(|w| w.set_mdf1sel(kernel_clock));
    rcc.ahb1enr().modify(|w| w.set_mdf1en(true));
    rcc.ahb1rstr().modify(|w| w.set_mdf1rst(true));
    rcc.ahb1rstr().modify(|w| w.set_mdf1rst(false));

    write(MDF_CKGCR, 0);
    write(MDF_GCR, 0);
    for filter in FILTERS {
        write(register(MDF_DFLTCR0, filter), 0);
        write(register(MDF_SITFCR0, filter), 0);
    }

    let divider = u32::from(config.output_clock_divider - 1);
    let processing_divider = u32::from(config.processing_divider - 1);
    // CCK1 and its divider are only needed by the five additional filters.
    // Keeping them disabled in mono avoids starting an unused microphone
    // clock domain and mirrors the single-filter reference recorder.
    let ckgcr = (1 << 0)
        | (1 << 1)
        | (1 << 5)
        | (divider << 16)
        | (processing_divider << 24)
        | if config.requested.mode == MicrophoneMode::Hexaphonic {
            (1 << 2) | (1 << 6)
        } else {
            0
        };
    write(MDF_CKGCR, ckgcr);

    let cck0 = (1 << 0) | (1 << 4) | (4 << 8);
    let cck1 = (1 << 0) | (1 << 1) | (1 << 4) | (4 << 8);
    write(register(MDF_SITFCR0, 0), cck0);
    if config.requested.mode == MicrophoneMode::Hexaphonic {
        for interface in 1..=3 {
            write(register(MDF_SITFCR0, interface), cck1);
        }
    }

    let mode = match config.requested.sinc_filter {
        SincFilter::Sinc4 => 4,
        SincFilter::Sinc5 => 5,
    };
    for index in 0..config.requested.mode.channel_count() {
        write(register(MDF_BSMXCR0, index), BITSTREAM_SELECTS[index]);
        let scale = u32::from(config.requested.cic_scale.bits());
        let cic = mode << 4 | (u32::from(config.decimation) - 1) << 8 | scale << 20;
        write(register(MDF_DFLTCICR0, index), cic);
        let hpf_bypass = u32::from(!config.requested.high_pass_filter);
        let reshape_bypass = u32::from(matches!(
            config.requested.reshape_filter,
            ReshapeFilter::Bypass
        ));
        // RSFLTD=0 selects /4 when the reshape filter is enabled.
        write(
            register(MDF_DFLTRSFR0, index),
            reshape_bypass | (hpf_bypass << 7),
        );
    }
}

fn enable_filters(mode: MicrophoneMode) {
    for filter in 0..mode.channel_count() {
        write(register(MDF_DFLTCR0, filter), (1 << 0) | (1 << 1));
    }
}

fn disable_filters() {
    for filter in FILTERS {
        write(register(MDF_DFLTCR0, filter), 0);
    }
}

fn dfltdr_ptr(filter: usize) -> *mut u32 {
    (MDF1_BASE + register(MDF_DFLTDR0, filter)) as *mut u32
}

fn filter_status(filter: usize) -> u32 {
    unsafe { ptr::read_volatile((MDF1_BASE + register(MDF_DFLTISR0, filter)) as *const u32) }
}

fn write(offset: usize, value: u32) {
    unsafe { ptr::write_volatile((MDF1_BASE + offset) as *mut u32, value) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mic_array::{MicrophonePreset, SampleRate};

    #[test]
    fn all_preset_rates_resolve_to_valid_microphone_clocks() {
        for rate in [
            SampleRate::Hz8000,
            SampleRate::Hz16000,
            SampleRate::Hz32000,
            SampleRate::Hz44100,
            SampleRate::Hz96000,
        ] {
            let resolved = resolve_config(MicrophoneConfig {
                sample_rate: rate,
                decimation: Decimation::Auto,
                ..MicrophoneConfig::default()
            })
            .unwrap();
            assert!(valid_operating_clock(resolved.microphone_clock_hz));
        }
    }

    #[test]
    fn hardware_profiles_resolve_exactly_for_every_rate_and_channel_mode() {
        for mode in [MicrophoneMode::Mono, MicrophoneMode::Hexaphonic] {
            for rate in super::super::quality::RATES {
                let profile = super::super::quality::QualityProfile::new(rate, mode).unwrap();
                let resolved = resolve_config(profile.capture).unwrap();
                assert_eq!(resolved.actual_sample_rate_hz, rate);
                assert_eq!(
                    resolved.microphone_clock_hz / u32::from(resolved.total_decimation),
                    rate
                );
                assert!(resolved.cic_output_bits <= 26);
                assert!(resolved.requested.high_pass_filter);
                assert_eq!(
                    resolved.requested.reshape_filter,
                    ReshapeFilter::DecimateBy4
                );
            }
        }
    }

    #[test]
    fn table_376_limits_are_enforced() {
        for (filter, maximum) in [(SincFilter::Sinc4, 76), (SincFilter::Sinc5, 32)] {
            let valid = resolve_config(MicrophoneConfig {
                sinc_filter: filter,
                decimation: Decimation::Ratio(maximum),
                reshape_filter: ReshapeFilter::Bypass,
                sample_rate: SampleRate::Hz16000,
                ..MicrophoneConfig::default()
            });
            assert!(valid.is_ok());
            assert_eq!(cic_output_bits(filter, maximum), 26);

            let invalid = resolve_config(MicrophoneConfig {
                sinc_filter: filter,
                decimation: Decimation::Ratio(maximum + 1),
                ..MicrophoneConfig::default()
            });
            assert_eq!(invalid, Err(Error::CicOutputTooWide));
        }
    }

    #[test]
    fn selected_table_384_presets_resolve() {
        for preset in [
            MicrophonePreset::Table384Config1_8Khz,
            MicrophonePreset::Table384Config2_16Khz,
            MicrophonePreset::Table384Config3_8Khz,
            MicrophonePreset::Table384Config7_16Khz,
            MicrophonePreset::Table384Config8_16Khz,
            MicrophonePreset::Hse16MhzHclk80Exact16Khz,
            MicrophonePreset::ReferenceSinc4_16Khz,
            MicrophonePreset::ReferenceSinc5_16Khz,
            MicrophonePreset::ReferenceSinc5_16KhzHiperf,
        ] {
            assert!(resolve_config(MicrophoneConfig::from_preset(preset)).is_ok());
        }
    }

    #[test]
    fn hse_derived_80mhz_preset_is_exactly_16khz() {
        let resolved = resolve_config(MicrophoneConfig::from_preset(
            MicrophonePreset::Hse16MhzHclk80Exact16Khz,
        ))
        .unwrap();

        assert_eq!(resolved.clock_divider, 25);
        assert_eq!(resolved.decimation, 25);
        assert_eq!(resolved.total_decimation, 100);
        assert_eq!(resolved.microphone_clock_hz, 1_600_000);
        assert_eq!(resolved.actual_sample_rate_hz, 16_000);
        assert_eq!(resolved.cic_output_bits, 25);
    }

    #[test]
    fn reference_preset_matches_the_hardware_validated_smoke_test() {
        let resolved = resolve_config(MicrophoneConfig::from_preset(
            MicrophonePreset::ReferenceSinc4_16Khz,
        ))
        .unwrap();

        assert_eq!(resolved.clock_divider, 13);
        assert_eq!(resolved.decimation, 192);
        assert_eq!(resolved.total_decimation, 192);
        assert_eq!(resolved.microphone_clock_hz, 3_076_923);
        assert_eq!(resolved.actual_sample_rate_hz, 16_025);
        assert_eq!(resolved.cic_output_bits, 32);
    }

    #[test]
    fn sinc5_reference_preset_uses_reshape_hpf_and_exact_16khz() {
        let resolved = resolve_config(MicrophoneConfig::from_preset(
            MicrophonePreset::ReferenceSinc5_16Khz,
        ))
        .unwrap();

        assert_eq!(resolved.requested.sinc_filter, SincFilter::Sinc5);
        assert_eq!(
            resolved.requested.reshape_filter,
            ReshapeFilter::DecimateBy4
        );
        assert!(resolved.requested.high_pass_filter);
        assert_eq!(resolved.clock_divider, 25);
        assert_eq!(resolved.decimation, 25);
        assert_eq!(resolved.total_decimation, 100);
        assert_eq!(resolved.microphone_clock_hz, 1_600_000);
        assert_eq!(resolved.actual_sample_rate_hz, 16_000);
        assert_eq!(resolved.cic_output_bits, 25);
    }

    #[test]
    fn sinc5_hiperf_preset_uses_3p2mhz_clock_and_exact_16khz() {
        let resolved = resolve_config(MicrophoneConfig::from_preset(
            MicrophonePreset::ReferenceSinc5_16KhzHiperf,
        ))
        .unwrap();

        assert_eq!(resolved.requested.kernel_clock, MdfKernelClock::Pll3Q96Mhz);
        assert_eq!(resolved.requested.sinc_filter, SincFilter::Sinc5);
        assert_eq!(
            resolved.requested.reshape_filter,
            ReshapeFilter::DecimateBy4
        );
        assert!(resolved.requested.high_pass_filter);
        assert_eq!(resolved.clock_divider, 15);
        assert_eq!(resolved.decimation, 50);
        assert_eq!(resolved.total_decimation, 200);
        assert_eq!(resolved.microphone_clock_hz, 3_200_000);
        assert_eq!(resolved.actual_sample_rate_hz, 16_000);
        assert_eq!(resolved.cic_output_bits, 30);
    }
}
