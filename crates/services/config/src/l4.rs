//! STM32L476RG journal in the final two 2 KiB flash pages. The application
//! linker script must reserve 0x080FF000..0x08100000 from all loadable sections.
use crate::persistence::{Error, FlashStorage, MappedFlashStorage, RECORD_BYTES};
use embassy_stm32::{
    flash::{Blocking, Flash, FLASH_BASE, FLASH_SIZE, MAX_ERASE_SIZE, WRITE_SIZE},
    peripherals::FLASH,
    Peri,
};

pub const SLOT_BYTES: usize = 2048;
pub const CONFIG_OFFSET: usize = 1024 * 1024 - 2 * SLOT_BYTES;
const _: () = assert!(RECORD_BYTES <= SLOT_BYTES);

pub struct L4Flash<'a> {
    flash: Flash<'a, Blocking>,
}
impl<'a> L4Flash<'a> {
    pub fn new(peripheral: Peri<'a, FLASH>) -> Result<Self, Error> {
        if FLASH_SIZE != 1024 * 1024 || MAX_ERASE_SIZE != SLOT_BYTES || WRITE_SIZE != 8 {
            return Err(Error::Incompatible);
        }
        Ok(Self {
            flash: Flash::new_blocking(peripheral),
        })
    }
    fn address(slot: usize, offset: usize, length: usize) -> Result<u32, Error> {
        if slot >= 2
            || offset
                .checked_add(length)
                .is_none_or(|end| end > SLOT_BYTES)
        {
            return Err(Error::Capacity);
        }
        Ok((CONFIG_OFFSET + slot * SLOT_BYTES + offset) as u32)
    }
}
impl FlashStorage for L4Flash<'_> {
    fn read(&mut self, slot: usize, offset: usize, output: &mut [u8]) -> Result<(), Error> {
        self.flash
            .blocking_read(Self::address(slot, offset, output.len())?, output)
            .map_err(|_| Error::Io)
    }
    fn erase(&mut self, slot: usize) -> Result<(), Error> {
        let start = Self::address(slot, 0, SLOT_BYTES)?;
        self.flash
            .blocking_erase(start, start + SLOT_BYTES as u32)
            .map_err(|_| Error::Io)
    }
    fn write(&mut self, slot: usize, offset: usize, input: &[u8]) -> Result<(), Error> {
        self.flash
            .blocking_write(Self::address(slot, offset, input.len())?, input)
            .map_err(|_| Error::Io)
    }
}

impl MappedFlashStorage for L4Flash<'_> {
    fn mapped_slot(&self, slot: usize) -> Result<&[u8], Error> {
        let offset = Self::address(slot, 0, RECORD_BYTES)? as usize;
        // SAFETY: this driver's unique FLASH ownership and checked geometry
        // protect the reserved pages. Mutating them requires &mut self.
        Ok(unsafe {
            core::slice::from_raw_parts((FLASH_BASE as usize + offset) as *const u8, RECORD_BYTES)
        })
    }
}
