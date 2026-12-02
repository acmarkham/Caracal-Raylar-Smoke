//! STM32U595 journal in the final two 8 KiB erase pages. Images using this
//! backend must link with config-u5.x, which bounds both code and data LMAs.
use crate::persistence::{Error, FlashStorage, MappedFlashStorage, RECORD_BYTES};
use embassy_stm32::{
    flash::{Blocking, Flash, FLASH_BASE, FLASH_SIZE, MAX_ERASE_SIZE, WRITE_SIZE},
    peripherals::FLASH,
    Peri,
};

pub const SLOT_BYTES: usize = 8192;
pub const CONFIG_OFFSET: usize = 4 * 1024 * 1024 - 2 * SLOT_BYTES;
pub const CONFIG_ADDRESS: usize = 0x0800_0000 + CONFIG_OFFSET;
const _: () = assert!(RECORD_BYTES <= SLOT_BYTES);

pub struct U5Flash<'a> {
    flash: Flash<'a, Blocking>,
}
impl<'a> U5Flash<'a> {
    pub fn new(peripheral: Peri<'a, FLASH>) -> Result<Self, Error> {
        if FLASH_SIZE != 4 * 1024 * 1024 || MAX_ERASE_SIZE != SLOT_BYTES || WRITE_SIZE != 16 {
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
impl FlashStorage for U5Flash<'_> {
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

impl MappedFlashStorage for U5Flash<'_> {
    fn mapped_slot(&self, slot: usize) -> Result<&[u8], Error> {
        let offset = Self::address(slot, 0, RECORD_BYTES)? as usize;
        // SAFETY: geometry/bounds were checked above. The uniquely owned FLASH
        // peripheral controls these reserved pages; a shared borrow prevents
        // erase/write through this owner while the slice is in use.
        Ok(unsafe {
            core::slice::from_raw_parts((FLASH_BASE as usize + offset) as *const u8, RECORD_BYTES)
        })
    }
}
