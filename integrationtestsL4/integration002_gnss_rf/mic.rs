//! Experiment-local DFSDM adapter. Does not alter the production board driver.
//! RM0351: CKOUTDIV/source may change only with DFSDMEN=0 and filters stopped.
use caracal_evo::dfsdm::{self, CH0, FLT_CR1, FLT_CR2, FLT_FCR, FLT_ICR, FLT_ISR};
use embassy_stm32::{
    gpio::{AfType, Flex, OutputType, Pull, Speed},
    pac, peripherals, Peri,
};
use embassy_time::{Duration, Instant, Timer};
use integration_test_l4_002_gnss_rf::{
    active_clock_faults, conversion_overruns, AudioProfile, ClockSlew, ACTIVE_CHANNELS,
    ACTIVE_CLOCK_MASK, OVERRUN_MASK,
};

pub struct Mic {
    pins: [Flex<'static>; 5],
    profile: AudioProfile,
}
fn write(offset: usize, value: u32) {
    unsafe { core::ptr::write_volatile((pac::DFSDM1 as usize + offset) as *mut u32, value) };
}
fn config(filter: usize) -> u32 {
    (1 << 29)
        | (((2 * filter + 1) as u32) << 24)
        | (1 << 21)
        | (1 << 18)
        | if filter == 0 { 0 } else { 1 << 19 }
}
impl Mic {
    pub fn new(
        clock: Peri<'static, peripherals::PC2>,
        a: Peri<'static, peripherals::PB12>,
        b: Peri<'static, peripherals::PC7>,
        c: Peri<'static, peripherals::PB6>,
        d: Peri<'static, peripherals::PB10>,
    ) -> Self {
        let mut pins = [
            Flex::new(clock),
            Flex::new(a),
            Flex::new(b),
            Flex::new(c),
            Flex::new(d),
        ];
        for p in &mut pins[1..] {
            p.set_as_af_unchecked(6, AfType::input(Pull::None));
        }
        Self {
            pins,
            profile: integration_test_l4_002_gnss_rf::AUDIO_PROFILES[0],
        }
    }
    pub fn configure(&mut self, profile: AudioProfile) {
        self.profile = profile;
        pac::RCC.apb2enr().modify(|w| w.set_dfsdmen(true));
        // DMA is stopped by our sole owner before every call. Reset also removes
        // stale channel enables when moving from capture to clock-only.
        pac::RCC.apb2rstr().modify(|w| w.set_dfsdmrst(true));
        pac::RCC.apb2rstr().modify(|w| w.set_dfsdmrst(false));
        pac::RCC
            .ccipr()
            .modify(|w| w.set_dfsdmsel(pac::rcc::vals::Dfsdmsel::from_bits(0)));
        self.pins[0].set_as_af_unchecked(
            6,
            AfType::output(
                OutputType::PushPull,
                match profile.edge {
                    ClockSlew::VeryHigh => Speed::VeryHigh,
                    ClockSlew::Medium => Speed::Medium,
                    ClockSlew::Low => Speed::Low,
                },
            ),
        );
        write(CH0, (profile.divider - 1) << 16);
        for f in 0..4 {
            let ch = 2 * f + 1;
            write(ch * 0x20 + 4, profile.shift() << 3);
            write(ch * 0x20, 0); // Clock-only leaves channel processing disabled.
            write(FLT_CR1 + f * 0x80, config(f));
            write(FLT_CR2 + f * 0x80, 0);
            write(
                FLT_FCR + f * 0x80,
                (4 << 29) | ((profile.fosr() - 1) << 16) | (profile.iosr() - 1),
            );
        }
        write(CH0, dfsdm::read(CH0) | (1 << 31));
        defmt::assert!(dfsdm::read(CH0) == ((profile.divider - 1) << 16) | (1 << 31));
    }
    /// RM0351 clock absence sequence: CHEN first, clear/poll CKABF until
    /// synchronized, then enable CKABEN. CKABF is held set while CHEN=0 or
    /// the transceiver is unsynchronized. All channel flags live in FLT0ISR.
    pub async fn synchronize_channels(&mut self, mode: u32) -> bool {
        let begun = Instant::now();
        let initial = dfsdm::read(FLT_ISR);
        for ch in ACTIVE_CHANNELS {
            write(ch * 0x20, (1 << 7) | (1 << 2));
        }
        let deadline = begun + Duration::from_millis(2);
        let mut attempts = 0u32;
        loop {
            attempts += 1;
            write(FLT_ICR, ACTIVE_CLOCK_MASK);
            Timer::after_micros(5).await;
            if active_clock_faults(dfsdm::read(FLT_ISR)) == 0 {
                break;
            }
            if Instant::now() >= deadline {
                self.sync_log(mode, initial, attempts, begun, false);
                return false;
            }
        }
        for ch in ACTIVE_CHANNELS {
            write(ch * 0x20, dfsdm::read(ch * 0x20) | (1 << 6));
        }
        // Check again after arming detection; never clear/ignore CKABF during capture.
        Timer::after_micros(5).await;
        let ready = active_clock_faults(dfsdm::read(FLT_ISR)) == 0;
        self.sync_log(mode, initial, attempts, begun, ready);
        ready
    }
    fn sync_log(&self, mode: u32, initial: u32, attempts: u32, begun: Instant, ready: bool) {
        defmt::info!("RFTEST sync ms={} cycle={} mode=0 requested_mode={} ready={} attempts={} elapsed_us={} initial_isr=0x{:08x} final_isr=0x{:08x} active_clock_mask=0x{:08x}",
            crate::ms(),crate::CYCLE.load(core::sync::atomic::Ordering::Relaxed),mode,ready,attempts,(Instant::now()-begun).as_micros(),initial,dfsdm::read(FLT_ISR),ACTIVE_CLOCK_MASK);
    }
    pub fn start_filters(&mut self) {
        defmt::assert!(active_clock_faults(dfsdm::read(FLT_ISR)) == 0);
        for ch in ACTIVE_CHANNELS {
            defmt::assert!(dfsdm::read(ch * 0x20) == (1 << 7) | (1 << 6) | (1 << 2));
        }
        for f in (0..4).rev() {
            write(FLT_ICR + f * 0x80, OVERRUN_MASK);
            write(FLT_CR1 + f * 0x80, config(f) | 1);
        }
        write(FLT_CR1, config(0) | 1 | (1 << 17));
        for f in 0..4 {
            defmt::assert!(dfsdm::read(FLT_CR1 + f * 0x80) == config(f) | 1);
            defmt::assert!(
                dfsdm::read(FLT_FCR + f * 0x80)
                    == (4 << 29) | ((self.profile.fosr() - 1) << 16) | (self.profile.iosr() - 1)
            );
        }
    }
    pub fn stop(&mut self) {
        for f in 0..4 {
            write(FLT_CR1 + f * 0x80, config(f));
            write((2 * f + 1) * 0x20, 0);
        }
        write(CH0, dfsdm::read(CH0) & !(1 << 31));
        // Four system clocks are sufficient for CKOUT to stop (system source).
        cortex_m::asm::delay(8);
    }
    pub fn evidence(&self, mode: u32, filters: u32) {
        for f in 0..4 {
            defmt::assert!((dfsdm::read(FLT_CR1 + f * 0x80) & 1 != 0) == (filters != 0));
            defmt::assert!(
                dfsdm::read(FLT_FCR + f * 0x80)
                    == (4 << 29) | ((self.profile.fosr() - 1) << 16) | (self.profile.iosr() - 1)
            );
        }
        defmt::info!("RFTEST mic ms={} cycle={} mode=0 requested_mode={} pdm_hz={} divider={} slew={} fosr={} iosr={} shift={} filters={} ch0=0x{:08x} fcr=0x{:08x} gpioc_ospeedr=0x{:08x}",
            crate::ms(),crate::CYCLE.load(core::sync::atomic::Ordering::Relaxed),mode,self.profile.pdm_hz(),self.profile.divider,self.profile.slew(),self.profile.fosr(),self.profile.iosr(),self.profile.shift(),filters,
            dfsdm::read(CH0),dfsdm::read(FLT_FCR),pac::GPIOC.ospeedr().read().0);
    }
    pub fn fault(&self, reason: &str, mode: u32, filter: usize, bank: u32, observed: u32) -> ! {
        let global = dfsdm::read(FLT_ISR);
        defmt::error!("RFTEST fault ms={} cycle={} mode={} requested_mode={} component={} filter={} bank={} pdm_hz={} slew={} isr=0x{:08x} rovrf={} jovrf={} clock_faults=0x{:02x} global_isr=0x{:08x}",
            crate::ms(),crate::CYCLE.load(core::sync::atomic::Ordering::Relaxed),crate::MODE.load(core::sync::atomic::Ordering::Relaxed),mode,reason,filter,bank,self.profile.pdm_hz(),self.profile.slew(),observed,
            conversion_overruns(observed)&8!=0,conversion_overruns(observed)&4!=0,active_clock_faults(global),global);
        defmt::error!("RFTEST registers ms={} cycle={} ch0=0x{:08x} ch1=0x{:08x} ch3=0x{:08x} ch5=0x{:08x} ch7=0x{:08x} isr0=0x{:08x} isr1=0x{:08x} isr2=0x{:08x} isr3=0x{:08x} dma_isr=0x{:08x} ndtr0={} ndtr1={} ndtr2={} ndtr3={}",
            crate::ms(),crate::CYCLE.load(core::sync::atomic::Ordering::Relaxed),dfsdm::read(CH0),dfsdm::read(0x20),dfsdm::read(0x60),dfsdm::read(0xa0),dfsdm::read(0xe0),
            global,dfsdm::read(FLT_ISR+0x80),dfsdm::read(FLT_ISR+0x100),dfsdm::read(FLT_ISR+0x180),pac::DMA1.isr().read().0,
            pac::DMA1.ch(3).ndtr().read().ndt(),pac::DMA1.ch(4).ndtr().read().ndt(),pac::DMA1.ch(5).ndtr().read().ndt(),pac::DMA1.ch(6).ndtr().read().ndt());
        defmt::panic!("RFTEST capture stopped");
    }
}
