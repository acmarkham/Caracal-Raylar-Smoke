//! Four hardware-filtered PDM channels. Capture preempts codec and filesystem work.
use caracal_evo::{dfsdm, pcm::pcm24};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use embassy_stm32::{
    bind_interrupts,
    dma::{self, ReadableRingBuffer, TransferOptions},
    interrupt::typelevel,
    pac, peripherals, Peri,
};
use embassy_sync::{
    blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel, signal::Signal,
};
use embassy_time::{with_timeout, Duration, Timer};
use integration_test_l4_002_gnss_rf::{active_clock_faults, conversion_overruns, AudioRun, Mode};

pub const HALF: usize = 128;
const RING: usize = HALF * 2;
pub static START: Signal<CriticalSectionRawMutex, AudioRun> = Signal::new();
pub static ARMED: Signal<CriticalSectionRawMutex, ()> = Signal::new();
pub static DONE: Signal<CriticalSectionRawMutex, ()> = Signal::new();
pub static STOP: AtomicBool = AtomicBool::new(false);
pub static SAMPLES: AtomicU32 = AtomicU32::new(0);
pub static ERRORS: AtomicU32 = AtomicU32::new(0);
pub static QUEUE_ERRORS: AtomicU32 = AtomicU32::new(0);
pub static PCM: Channel<CriticalSectionRawMutex, [i32; HALF * 4], 12> = Channel::new();
static mut WORDS: [[u32; RING]; 4] = [[0; RING]; 4];
static EXECUTOR: embassy_executor::InterruptExecutor = embassy_executor::InterruptExecutor::new();
struct CaptureIrq;
impl typelevel::Handler<typelevel::TIM6_DAC> for CaptureIrq {
    unsafe fn on_interrupt() {
        EXECUTOR.on_interrupt();
    }
}
pub fn spawner() -> embassy_executor::SendSpawner {
    use embassy_stm32::interrupt::{InterruptExt, Priority};
    embassy_stm32::interrupt::TIM6_DAC.set_priority(Priority::P1);
    EXECUTOR.start(embassy_stm32::interrupt::TIM6_DAC)
}
bind_interrupts!(struct Irqs {
    TIM6_DAC => CaptureIrq;
    DMA1_CHANNEL4 => dma::InterruptHandler<peripherals::DMA1_CH4>;
    DMA1_CHANNEL5 => dma::InterruptHandler<peripherals::DMA1_CH5>;
    DMA1_CHANNEL6 => dma::InterruptHandler<peripherals::DMA1_CH6>;
    DMA1_CHANNEL7 => dma::InterruptHandler<peripherals::DMA1_CH7>;
});

#[embassy_executor::task]
pub async fn capture(
    clock: Peri<'static, peripherals::PC2>,
    a: Peri<'static, peripherals::PB12>,
    b: Peri<'static, peripherals::PC7>,
    c: Peri<'static, peripherals::PB6>,
    d: Peri<'static, peripherals::PB10>,
    mut dma0: Peri<'static, peripherals::DMA1_CH4>,
    mut dma1: Peri<'static, peripherals::DMA1_CH5>,
    mut dma2: Peri<'static, peripherals::DMA1_CH6>,
    mut dma3: Peri<'static, peripherals::DMA1_CH7>,
) {
    let mut run = START.wait().await;
    let mut mic = crate::mic::Mic::new(clock, a, b, c, d);
    let [buf0, buf1, buf2, buf3] = unsafe { &mut *core::ptr::addr_of_mut!(WORDS) };
    loop {
        STOP.store(false, Relaxed);
        while PCM.try_receive().is_ok() {}
        pac::RCC.apb2enr().modify(|w| w.set_dfsdmen(true));
        mic.configure(run.profile);
        Timer::after_millis(100).await; // ICS-41350 wake-up/settling, outside state timing.
        if run.mode == Mode::ClockOnly {
            mic.evidence(run.mode as u32, 0);
            for ch in 3..7 {
                defmt::assert!(!pac::DMA1.ch(ch).cr().read().en());
            }
            ARMED.signal(());
            while !STOP.load(Relaxed) {
                Timer::after_millis(20).await;
            }
            mic.stop();
            pac::RCC.apb2enr().modify(|w| w.set_dfsdmen(false));
            DONE.signal(());
            run = START.wait().await;
            continue;
        }
        if !mic.synchronize_channels(run.mode as u32).await {
            ERRORS.fetch_add(1, Relaxed);
            mic.fault(
                "dfsdm_startup_clock",
                run.mode as u32,
                0,
                0,
                dfsdm::read(dfsdm::FLT_ISR),
            );
        }
        let mut r0 = unsafe {
            ReadableRingBuffer::new(
                dma::Channel::new(dma0.reborrow(), Irqs),
                0,
                dfsdm::filter_data_ptr(0),
                &mut *buf0,
                TransferOptions::default(),
            )
        };
        let mut r1 = unsafe {
            ReadableRingBuffer::new(
                dma::Channel::new(dma1.reborrow(), Irqs),
                0,
                dfsdm::filter_data_ptr(1),
                &mut *buf1,
                TransferOptions::default(),
            )
        };
        let mut r2 = unsafe {
            ReadableRingBuffer::new(
                dma::Channel::new(dma2.reborrow(), Irqs),
                0,
                dfsdm::filter_data_ptr(2),
                &mut *buf2,
                TransferOptions::default(),
            )
        };
        let mut r3 = unsafe {
            ReadableRingBuffer::new(
                dma::Channel::new(dma3.reborrow(), Irqs),
                0,
                dfsdm::filter_data_ptr(3),
                &mut *buf3,
                TransferOptions::default(),
            )
        };
        r0.set_alignment(HALF);
        r1.set_alignment(HALF);
        r2.set_alignment(HALF);
        r3.set_alignment(HALF);
        r0.start();
        r1.start();
        r2.start();
        r3.start();
        mic.start_filters();
        mic.evidence(run.mode as u32, 4);
        ARMED.signal(());
        let mut process = [[0u32; HALF]; 4];
        let mut bank = 0u32;
        while !STOP.load(Relaxed) {
            let [a, b, c, d] = &mut process;
            let read = with_timeout(
                Duration::from_secs(1),
                embassy_futures::join::join4(
                    r0.read_exact(a),
                    r1.read_exact(b),
                    r2.read_exact(c),
                    r3.read_exact(d),
                ),
            )
            .await;
            bank = bank.wrapping_add(1);
            if !matches!(read, Ok((Ok(_), Ok(_), Ok(_), Ok(_)))) {
                ERRORS.fetch_add(1, Relaxed);
                mic.fault(
                    "audio_dma",
                    run.mode as u32,
                    0,
                    bank,
                    dfsdm::read(dfsdm::FLT_ISR),
                );
            }
            let global = dfsdm::read(dfsdm::FLT_ISR);
            if active_clock_faults(global) != 0 {
                ERRORS.fetch_add(1, Relaxed);
                mic.fault("dfsdm_clock", run.mode as u32, 0, bank, global);
            }
            for filter in 0..4 {
                let status = dfsdm::read(dfsdm::FLT_ISR + filter * 0x80);
                if conversion_overruns(status) != 0 {
                    ERRORS.fetch_add(1, Relaxed);
                    mic.fault("dfsdm_overrun", run.mode as u32, filter, bank, status);
                }
            }
            if STOP.load(Relaxed) {
                break;
            }
            if run.mode != Mode::CaptureOnly {
                let block = core::array::from_fn(|i| pcm24(process[i % 4][i / 4]));
                if PCM.try_send(block).is_err() {
                    QUEUE_ERRORS.fetch_add(1, Relaxed);
                    defmt::panic!("RFTEST fault ms={} component=audio_queue", crate::ms());
                }
            }
            SAMPLES.fetch_add(HALF as u32, Relaxed);
        }
        mic.stop();
        drop((r0, r1, r2, r3));
        pac::RCC.apb2enr().modify(|w| w.set_dfsdmen(false));
        for ch in 3..7 {
            defmt::assert!(!pac::DMA1.ch(ch).cr().read().en());
        }
        DONE.signal(());
        run = START.wait().await;
    }
}
