//! RM0351 DFSDM registers are untyped in the pinned PAC. Keep accesses here.
use crate::pcm::{DfsdmProfile, CLOCK_DIVIDER, FOSR, IOSR, RIGHT_SHIFT, SINC_ORDER};
use core::sync::atomic::{AtomicBool, Ordering};
use embassy_stm32::{
    gpio::{AfType, Flex, OutputType, Pull, Speed},
    pac,
    peripherals::{PB10, PB12, PB6, PC2, PC7},
    Peri,
};
static CLAIMED: AtomicBool = AtomicBool::new(false);

pub const CH0: usize = 0;
pub const CH1: usize = 0x20;
pub const FLT_CR1: usize = 0x100;
pub const FLT_CR2: usize = 0x104;
pub const FLT_ISR: usize = 0x108;
pub const FLT_ICR: usize = 0x10c;
pub const FLT_FCR: usize = 0x114;
pub const FLT_RDATAR: usize = 0x11c;
const FILTER_CONFIG: u32 = (1 << 29) | (1 << 24) | (1 << 21) | (1 << 18); // FAST, RCH1, RDMAEN, RCONT.

pub fn read(offset: usize) -> u32 {
    unsafe { core::ptr::read_volatile((pac::DFSDM1 as usize + offset) as *const u32) }
}

/// Four rising-edge microphone lanes, clocked and started by filter 0.
/// Lane order is PB12/CH1, PC7/CH3, PB6/CH5, PB10/CH7. The schematic
/// microphone pairs are M1/M5, M2/M6, M4/M8, M3/M7 respectively.
pub struct QuadDfsdm {
    _pins: [Flex<'static>; 5],
    profile: DfsdmProfile,
}
pub fn filter_data_ptr(filter: usize) -> *mut u32 {
    assert!(filter < 4);
    (pac::DFSDM1 as usize + FLT_RDATAR + filter * 0x80) as *mut u32
}
impl QuadDfsdm {
    pub fn new(
        clock: Peri<'static, PC2>,
        a: Peri<'static, PB12>,
        b: Peri<'static, PC7>,
        c: Peri<'static, PB6>,
        d: Peri<'static, PB10>,
    ) -> Self {
        Self::new_with_profile(
            clock,
            a,
            b,
            c,
            d,
            DfsdmProfile::for_rate(crate::pcm::SAMPLE_RATE).unwrap(),
        )
    }
    pub fn new_with_profile(
        clock: Peri<'static, PC2>,
        a: Peri<'static, PB12>,
        b: Peri<'static, PC7>,
        c: Peri<'static, PB6>,
        d: Peri<'static, PB10>,
        profile: DfsdmProfile,
    ) -> Self {
        defmt::assert!(DfsdmProfile::for_rate(profile.sample_rate_hz) == Some(profile));
        defmt::assert!(!CLAIMED.swap(true, Ordering::AcqRel));
        let mut pins = [
            Flex::new(clock),
            Flex::new(a),
            Flex::new(b),
            Flex::new(c),
            Flex::new(d),
        ];
        pins[0].set_as_af_unchecked(6, AfType::output(OutputType::PushPull, Speed::Low));
        for pin in &mut pins[1..] {
            pin.set_as_af_unchecked(6, AfType::input(Pull::None));
        }
        pac::RCC.apb2enr().modify(|w| w.set_dfsdmen(true));
        pac::RCC.apb2rstr().modify(|w| w.set_dfsdmrst(true));
        pac::RCC.apb2rstr().modify(|w| w.set_dfsdmrst(false));
        pac::RCC
            .ccipr()
            .modify(|w| w.set_dfsdmsel(pac::rcc::vals::Dfsdmsel::from_bits(0)));
        write(CH0, (profile.clock_divider() - 1) << 16);
        for filter in 0..4 {
            let channel = 2 * filter + 1;
            write(channel * 0x20 + 4, profile.right_shift << 3);
            write(channel * 0x20, (1 << 7) | (1 << 6) | (1 << 2));
            write(FLT_CR2 + filter * 0x80, 0);
            write(
                FLT_FCR + filter * 0x80,
                (SINC_ORDER << 29) | ((profile.fosr - 1) << 16) | (IOSR - 1),
            );
            write(FLT_CR1 + filter * 0x80, Self::config(filter));
        }
        write(CH0, read(CH0) | (1 << 31));
        Self {
            _pins: pins,
            profile,
        }
    }
    fn config(filter: usize) -> u32 {
        (1 << 29)
            | (((2 * filter + 1) as u32) << 24)
            | (1 << 21)
            | (1 << 18)
            | if filter == 0 { 0 } else { 1 << 19 } // RSYNC: regular conversion follows filter 0.
    }
    /// Change hardware decimation/scaling only with conversions stopped.
    pub fn configure_stopped(&mut self, profile: DfsdmProfile) {
        defmt::assert!(DfsdmProfile::for_rate(profile.sample_rate_hz) == Some(profile));
        for filter in 0..4 {
            defmt::assert!(read(FLT_CR1 + filter * 0x80) & 1 == 0);
        }
        self.stop();
        self.profile = profile;
        // CKOUTDIV may change only while the common DFSDMEN is clear.
        write(CH0, (profile.clock_divider() - 1) << 16);
        for filter in 0..4 {
            let channel = 2 * filter + 1;
            write(channel * 0x20 + 4, profile.right_shift << 3);
            write(channel * 0x20, (1 << 7) | (1 << 6) | (1 << 2));
            write(
                FLT_FCR + filter * 0x80,
                (SINC_ORDER << 29) | ((profile.fosr - 1) << 16) | (IOSR - 1),
            );
        }
        write(CH0, read(CH0) | (1 << 31));
    }
    pub fn start(&mut self) {
        // All DMA channels must already be armed. Enable slaves first, then
        // software-start only the master, preserving a common sample epoch.
        defmt::assert!(read(CH0) == (1 << 31) | ((self.profile.clock_divider() - 1) << 16));
        defmt::assert!(
            pac::GPIOC.ospeedr().read().ospeedr(2) == pac::gpio::vals::Ospeedr::LOW_SPEED
        );
        for filter in (0..4).rev() {
            write(FLT_ICR + filter * 0x80, (1 << 17) | (1 << 3) | (1 << 2));
            write(FLT_CR1 + filter * 0x80, Self::config(filter) | 1);
        }
        write(FLT_CR1, Self::config(0) | 1 | (1 << 17));
        for filter in 0..4 {
            defmt::assert!(read(FLT_CR1 + filter * 0x80) == Self::config(filter) | 1);
            defmt::assert!(
                read(FLT_FCR + filter * 0x80)
                    == (SINC_ORDER << 29) | ((self.profile.fosr - 1) << 16) | (IOSR - 1)
            );
            defmt::assert!(read((2 * filter + 1) * 0x20 + 4) == self.profile.right_shift << 3);
            defmt::info!(
                "L4 QUAD filter={} channel={} cr1={:08x} fcr={:08x}",
                filter,
                2 * filter + 1,
                read(FLT_CR1 + filter * 0x80),
                read(FLT_FCR + filter * 0x80)
            );
        }
    }
    pub fn stop(&mut self) {
        for filter in 0..4 {
            write(FLT_CR1 + filter * 0x80, Self::config(filter));
            let channel = 2 * filter + 1;
            write(channel * 0x20, read(channel * 0x20) & !(1 << 7));
        }
        write(CH0, read(CH0) & !(1 << 31));
    }
}
fn write(offset: usize, value: u32) {
    unsafe {
        core::ptr::write_volatile((pac::DFSDM1 as usize + offset) as *mut u32, value);
    }
}
pub fn data_ptr() -> *mut u32 {
    (pac::DFSDM1 as usize + FLT_RDATAR) as *mut u32
}

pub struct Dfsdm {
    _clock: Flex<'static>,
    _data: Flex<'static>,
}
impl Dfsdm {
    pub fn new(clock: Peri<'static, PC2>, data: Peri<'static, PB12>) -> Self {
        // No DFSDM token is generated by the pinned HAL. This private adapter
        // owns the whole instance and rejects a second claim.
        defmt::assert!(!CLAIMED.swap(true, Ordering::AcqRel));
        let mut clock = Flex::new(clock);
        let mut data = Flex::new(data);
        clock.set_as_af_unchecked(6, AfType::output(OutputType::PushPull, Speed::Low));
        data.set_as_af_unchecked(6, AfType::input(Pull::None));
        pac::RCC.apb2enr().modify(|w| w.set_dfsdmen(true));
        pac::RCC.apb2rstr().modify(|w| w.set_dfsdmrst(true));
        pac::RCC.apb2rstr().modify(|w| w.set_dfsdmrst(false));
        pac::RCC
            .ccipr()
            .modify(|w| w.set_dfsdmsel(pac::rcc::vals::Dfsdmsel::from_bits(0)));
        write(CH0, (CLOCK_DIVIDER - 1) << 16);
        write(CH1 + 4, RIGHT_SHIFT << 3);
        write(CH1, (1 << 7) | (1 << 6) | (1 << 2)); // CHEN, CKABEN, internal CKOUT, rising.
        write(FLT_CR2, 0);
        write(
            FLT_FCR,
            (SINC_ORDER << 29) | ((FOSR - 1) << 16) | (IOSR - 1),
        );
        write(FLT_CR1, FILTER_CONFIG);
        write(CH0, read(CH0) | (1 << 31)); // Start clock before starting conversions.
        Self {
            _clock: clock,
            _data: data,
        }
    }
    pub fn start(&mut self) {
        write(FLT_ICR, (1 << 17) | (1 << 3) | (1 << 2));
        write(FLT_CR1, FILTER_CONFIG | 1);
        write(FLT_CR1, FILTER_CONFIG | 1 | (1 << 17)); // Software regular start, self-clearing.
        defmt::assert!(read(CH0) == (1 << 31) | ((CLOCK_DIVIDER - 1) << 16));
        defmt::assert!(read(CH1) == 0xc4 && read(CH1 + 4) == RIGHT_SHIFT << 3);
        defmt::assert!(read(FLT_FCR) == (SINC_ORDER << 29) | ((FOSR - 1) << 16) | (IOSR - 1));
        defmt::assert!(read(FLT_CR1) == (FILTER_CONFIG | 1));
        defmt::info!("L4 AUDIO registers ch0={:08x} ch1={:08x} ch1_shift={:08x} cr1={:08x} cr2={:08x} fcr={:08x} rcc_ccipr={:08x}",read(CH0),read(CH1),read(CH1+4),read(FLT_CR1),read(FLT_CR2),read(FLT_FCR),pac::RCC.ccipr().read().0);
    }
    pub fn stop(&mut self) {
        write(FLT_CR1, FILTER_CONFIG);
        write(CH1, read(CH1) & !(1 << 7));
        write(CH0, read(CH0) & !(1 << 31));
    }
}
