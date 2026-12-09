//! L4 SDMMC v1 adapter. Filesystem and partition behavior stays upstream.
use aligned::{Aligned, A4};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use embassy_stm32::sdmmc::sd::{Card, DataBlock, StorageDevice};
use embassy_stm32::{bind_interrupts, dma, interrupt, peripherals, sdmmc};
use raylar_drivers::storage::StorageBlockDevice;

#[cfg(feature = "sd-diagnostics")]
#[path = "sd_commands.rs"]
mod commands;
#[cfg(feature = "sd-diagnostics")]
#[path = "sd_diagnostics.rs"]
pub mod diagnostics;
#[cfg(feature = "sd-explicit-cmd13")]
#[path = "sd_cmd13.rs"]
mod post_write;
#[cfg(feature = "sd-diagnostics")]
#[path = "sd_recovery.rs"]
mod recovery;

/// Report the complete filesystem error over RTT, never through the SD syslog.
/// `verbose` enables successful operation boundaries in diagnostic builds.
pub fn observe<T, E: defmt::Format>(
    operation: &'static str,
    _verbose: bool,
    future: impl core::future::Future<Output = Result<T, E>>,
) -> impl core::future::Future<Output = Result<T, E>> {
    Observation {
        operation,
        future,
        #[cfg(feature = "sd-diagnostics")]
        verbose: _verbose,
        #[cfg(feature = "sd-diagnostics")]
        started: None,
    }
}

// A Future wrapper avoids an async fn retaining both its large input future
// and the moved await state in the L4's statically allocated executor task.
struct Observation<F> {
    operation: &'static str,
    future: F,
    #[cfg(feature = "sd-diagnostics")]
    verbose: bool,
    #[cfg(feature = "sd-diagnostics")]
    started: Option<embassy_time::Instant>,
}
impl<T, E: defmt::Format, F: core::future::Future<Output = Result<T, E>>> core::future::Future
    for Observation<F>
{
    type Output = Result<T, E>;
    fn poll(
        self: core::pin::Pin<&mut Self>,
        cx: &mut core::task::Context<'_>,
    ) -> core::task::Poll<Self::Output> {
        // SAFETY: `future` is structurally pinned and never moved or replaced.
        let this = unsafe { self.get_unchecked_mut() };
        #[cfg(feature = "sd-diagnostics")]
        let started = *this.started.get_or_insert_with(|| {
            if this.verbose {
                defmt::info!("L4 FS begin op={}", this.operation);
            }
            embassy_time::Instant::now()
        });
        let result = match unsafe { core::pin::Pin::new_unchecked(&mut this.future) }.poll(cx) {
            core::task::Poll::Pending => return core::task::Poll::Pending,
            core::task::Poll::Ready(result) => result,
        };
        if let Err(error) = &result {
            defmt::error!("L4 FS failed op={} error={}", this.operation, error);
        }
        #[cfg(feature = "sd-diagnostics")]
        if this.verbose || result.is_err() || started.elapsed().as_millis() >= 100 {
            defmt::info!(
                "L4 FS end op={} ok={} elapsed_us={} sd_reads={} sd_writes={} read_blocks={} write_blocks={}",
                this.operation, result.is_ok(), started.elapsed().as_micros(),
                READS.load(Ordering::Relaxed), WRITES.load(Ordering::Relaxed),
                READ_BLOCKS.load(Ordering::Relaxed), WRITE_BLOCKS.load(Ordering::Relaxed)
            );
        }
        core::task::Poll::Ready(result)
    }
}

pub static DMA_IRQS: AtomicU32 = AtomicU32::new(0);
pub static WRITE_ALLOWED: AtomicBool = AtomicBool::new(false);
pub static SD_IRQS: AtomicU32 = AtomicU32::new(0);
pub static READS: AtomicU32 = AtomicU32::new(0);
pub static WRITES: AtomicU32 = AtomicU32::new(0);
pub static READ_BLOCKS: AtomicU32 = AtomicU32::new(0);
pub static WRITE_BLOCKS: AtomicU32 = AtomicU32::new(0);
pub static MAX_READ_BLOCKS: AtomicU32 = AtomicU32::new(0);
pub static MAX_WRITE_BLOCKS: AtomicU32 = AtomicU32::new(0);

pub struct DmaCounter;
impl interrupt::typelevel::Handler<interrupt::typelevel::DMA2_CHANNEL5> for DmaCounter {
    unsafe fn on_interrupt() {
        DMA_IRQS.fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "sd-diagnostics")]
        diagnostics::dma_interrupt();
    }
}

pub struct SdCounter;
impl interrupt::typelevel::Handler<interrupt::typelevel::SDMMC1> for SdCounter {
    unsafe fn on_interrupt() {
        SD_IRQS.fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "sd-diagnostics")]
        diagnostics::sd_interrupt();
    }
}

bind_interrupts!(pub struct Irqs {
    SDMMC1 => SdCounter, sdmmc::InterruptHandler<peripherals::SDMMC1>;
    DMA2_CHANNEL5 => DmaCounter, dma::InterruptHandler<peripherals::DMA2_CH5>;
});

#[derive(Debug, defmt::Format)]
pub enum Error {
    Sd(sdmmc::Error),
    WriteProhibited,
    StackGuard,
    BufferOutsideSram1,
    OutOfRange,
    #[cfg(feature = "sd-diagnostics")]
    CardStatus(u32),
    #[cfg(feature = "sd-diagnostics")]
    UnexpectedResponse(u8),
    #[cfg(feature = "sd-diagnostics")]
    ReadRecovery(&'static str),
}

pub struct L4Sd<'a, 'b> {
    card: StorageDevice<'a, 'b, Card>,
}

impl<'a, 'b> L4Sd<'a, 'b> {
    pub fn new(card: StorageDevice<'a, 'b, Card>) -> Self {
        #[cfg(feature = "sd-single-block-writes")]
        defmt::info!("L4 SD controlled_test=single_block_writes write_command=CMD24");
        #[cfg(feature = "sd-explicit-cmd13")]
        defmt::info!("L4 SD controlled_test=explicit_cmd13 phase=after_hal_return require_state=4 require_ready=true budget_ms=1000 busy_poll_interval_ms=1");
        #[cfg(feature = "sd-diagnostics")]
        {
            defmt::info!("L4 SD read_timeout_diagnostics=true fresh_status=CMD13 error_recheck=CMD13 max_status_rechecks=1 recovery=CMD12 retry=CMD17 max_retries=1");
            defmt::info!(
                "L4 SD card cid={:?} csd={:?} scr={:?} sectors={} bytes={} trace={}",
                defmt::Debug2Format(&card.card().cid),
                defmt::Debug2Format(&card.card().csd),
                defmt::Debug2Format(&card.card().scr),
                card.card().csd.block_count(),
                card.card().csd.block_count() * 512,
                cfg!(feature = "sd-trace")
            );
            diagnostics::registers("initialized");
        }
        Self { card }
    }

    fn check_range(&self, lba: u32, blocks: usize) -> Result<(), Error> {
        if u64::from(lba) + blocks as u64 > self.card.card().csd.block_count() {
            return Err(Error::OutOfRange);
        }
        Ok(())
    }

    fn check_buffer(address: usize, bytes: usize) -> Result<(), Error> {
        if address < 0x2000_0000 || address.saturating_add(bytes) > 0x2001_8000 {
            return Err(Error::BufferOutsideSram1);
        }
        Ok(())
    }
}

impl StorageBlockDevice<512> for L4Sd<'_, '_> {
    type Error = Error;
    type Align = A4;

    async fn read(&mut self, lba: u32, data: &mut [Aligned<A4, [u8; 512]>]) -> Result<(), Error> {
        let validation = self.check_range(lba, data.len()).and_then(|()| {
            Self::check_buffer(data.as_ptr() as usize, core::mem::size_of_val(data))
        });
        if let Err(error) = validation {
            defmt::error!(
                "L4 SD read rejected lba={} blocks={} buffer={:08x} error={}",
                lba,
                data.len(),
                data.as_ptr() as usize,
                error
            );
            return Err(error);
        }
        // Same representation/alignment conversion as the upstream STM32 adapter.
        let blocks = unsafe {
            core::slice::from_raw_parts_mut(data.as_mut_ptr().cast::<DataBlock>(), data.len())
        };
        // Match Embassy's block adapter: CMD17 for one sector, CMD18 for more.
        // This also avoids the CMD12 stop required by a multi-block read.
        #[cfg(feature = "sd-diagnostics")]
        let trace = diagnostics::Transfer::begin(
            "read",
            if blocks.len() == 1 { 17 } else { 18 },
            lba,
            blocks.len(),
            blocks.as_ptr() as usize,
        );
        let transfer = async {
            if let [block] = blocks {
                self.card.read_block(lba, block).await
            } else {
                self.card.read_blocks(lba, blocks).await
            }
        };
        #[cfg(feature = "sd-diagnostics")]
        let result = trace.run(transfer).await;
        #[cfg(not(feature = "sd-diagnostics"))]
        let result = transfer.await;
        if let Err(error) = result {
            defmt::error!(
                "L4 SD read failed lba={} blocks={} error={}",
                lba,
                data.len(),
                error
            );
            #[cfg(feature = "sd-diagnostics")]
            if matches!(error, sdmmc::Error::Timeout | sdmmc::Error::SoftwareTimeout) {
                // The HAL future has returned and its receive/DMA cleanup has
                // completed. Query a NEW CMD13 before any explicit recovery.
                // The retry bypasses this adapter method to prevent recursion.
                if recovery::retry_read(&mut self.card, lba, blocks)
                    .await
                    .is_ok()
                {
                    READS.fetch_add(1, Ordering::Relaxed);
                    READ_BLOCKS.fetch_add(data.len() as u32, Ordering::Relaxed);
                    MAX_READ_BLOCKS.fetch_max(data.len() as u32, Ordering::Relaxed);
                    return Ok(());
                }
            }
            return Err(Error::Sd(error));
        }
        READS.fetch_add(1, Ordering::Relaxed);
        READ_BLOCKS.fetch_add(data.len() as u32, Ordering::Relaxed);
        MAX_READ_BLOCKS.fetch_max(data.len() as u32, Ordering::Relaxed);
        Ok(())
    }

    async fn write(&mut self, lba: u32, data: &[Aligned<A4, [u8; 512]>]) -> Result<(), Error> {
        let validation = (|| {
            if !crate::stack_probe::guard_intact() {
                return Err(Error::StackGuard);
            }
            if !WRITE_ALLOWED.load(Ordering::Relaxed) {
                return Err(Error::WriteProhibited);
            }
            self.check_range(lba, data.len())?;
            Self::check_buffer(data.as_ptr() as usize, core::mem::size_of_val(data))
        })();
        if let Err(error) = validation {
            defmt::error!(
                "L4 SD write rejected lba={} blocks={} buffer={:08x} error={}",
                lba,
                data.len(),
                data.as_ptr() as usize,
                error
            );
            return Err(error);
        }
        let blocks =
            unsafe { core::slice::from_raw_parts(data.as_ptr().cast::<DataBlock>(), data.len()) };
        // Controlled test: preserve sector order and observe each physical
        // CMD24 separately. Stop at the first error; never retry written data.
        #[cfg(feature = "sd-single-block-writes")]
        for (index, block) in blocks.iter().enumerate() {
            let block_lba = lba.checked_add(index as u32).ok_or(Error::OutOfRange)?;
            #[cfg(feature = "sd-diagnostics")]
            let trace = diagnostics::Transfer::begin(
                "write",
                24,
                block_lba,
                1,
                block as *const DataBlock as usize,
            );
            let transfer = self.card.write_block(block_lba, block);
            #[cfg(feature = "sd-diagnostics")]
            let result = trace.run(transfer).await;
            #[cfg(not(feature = "sd-diagnostics"))]
            let result = transfer.await;
            if let Err(error) = result {
                defmt::error!(
                    "L4 SD write failed lba={} blocks=1 error={}",
                    block_lba,
                    error
                );
                return Err(Error::Sd(error));
            }
            #[cfg(feature = "sd-explicit-cmd13")]
            post_write::poll_ready(self.card.card().rca).await?;
            WRITES.fetch_add(1, Ordering::Relaxed);
            WRITE_BLOCKS.fetch_add(1, Ordering::Relaxed);
            MAX_WRITE_BLOCKS.fetch_max(1, Ordering::Relaxed);
        }
        #[cfg(not(feature = "sd-single-block-writes"))]
        {
            // A one-sector write uses CMD24 and waits for the block CRC response.
            // CMD25 followed by CMD12 can leave some cards stuck in PRG when the
            // transfer contains only one sector.
            #[cfg(feature = "sd-diagnostics")]
            let trace = diagnostics::Transfer::begin(
                "write",
                if blocks.len() == 1 { 24 } else { 25 },
                lba,
                blocks.len(),
                blocks.as_ptr() as usize,
            );
            let transfer = async {
                if let [block] = blocks {
                    self.card.write_block(lba, block).await
                } else {
                    self.card.write_blocks(lba, blocks).await
                }
            };
            #[cfg(feature = "sd-diagnostics")]
            let result = trace.run(transfer).await;
            #[cfg(not(feature = "sd-diagnostics"))]
            let result = transfer.await;
            if let Err(error) = result {
                defmt::error!(
                    "L4 SD write failed lba={} blocks={} error={}",
                    lba,
                    blocks.len(),
                    error
                );
                return Err(Error::Sd(error));
            }
            #[cfg(feature = "sd-explicit-cmd13")]
            post_write::poll_ready(self.card.card().rca).await?;
            WRITES.fetch_add(1, Ordering::Relaxed);
            WRITE_BLOCKS.fetch_add(data.len() as u32, Ordering::Relaxed);
            MAX_WRITE_BLOCKS.fetch_max(data.len() as u32, Ordering::Relaxed);
        }
        Ok(())
    }

    async fn size(&mut self) -> Result<u64, Error> {
        Ok(self.card.card().csd.block_count() * 512)
    }
}
