//! Read-only SDMMC1/DMA2 channel 5 diagnostics. Never issue extra card commands.
use core::{
    future::Future,
    sync::atomic::{AtomicU32, Ordering::Relaxed},
    task::Poll,
};
use embassy_stm32::pac;
use embassy_time::{Instant, Timer};

static SEQUENCE: AtomicU32 = AtomicU32::new(0);
static SD_STATUS: AtomicU32 = AtomicU32::new(0);
static DMA_STATUS: AtomicU32 = AtomicU32::new(0);

// Called before Embassy's handlers can clear flags. Do not format RTT in IRQs.
pub(super) fn sd_interrupt() {
    let status = pac::SDMMC1.star().read().0;
    #[cfg(feature = "sd-explicit-cmd13")]
    super::post_write::interrupt(status);
    SD_STATUS.fetch_or(status, Relaxed);
}
pub(super) fn dma_interrupt() {
    DMA_STATUS.fetch_or(pac::DMA2.isr().read().0 & (0xf << 16), Relaxed);
}

pub fn registers(reason: &str) {
    let sd = pac::SDMMC1;
    let status = sd.star().read().0;
    let irq_status = SD_STATUS.load(Relaxed);
    let response_command = sd.respcmdr().read().respcmd();
    let response = sd.respr(0).read().0;
    defmt::info!(
        "L4 SD REGS reason={} sta={:08x} irq_sta={:08x} cmd={} arg={:08x} respcmd={} resp1={:08x} clkcr={:08x} power={:08x}",
        reason, status, irq_status, sd.cmdr().read().cmdindex(), sd.argr().read().0,
        response_command, response, sd.clkcr().read().0, sd.power().read().0
    );
    let flags = status | irq_status;
    defmt::info!("L4 SD FLAGS cmd_crc={} data_crc={} cmd_timeout={} data_timeout={} tx_underrun={} rx_overrun={} start_bit={} dma_error={}",
        flags & 1 != 0, flags & 2 != 0, flags & 4 != 0, flags & 8 != 0,
        flags & 16 != 0, flags & 32 != 0, flags & 512 != 0,
        (pac::DMA2.isr().read().0 | DMA_STATUS.load(Relaxed)) & (8 << 16) != 0);
    if matches!(response_command, 12 | 13 | 17 | 18 | 24 | 25) {
        defmt::info!(
            "L4 SD R1 state={} ready={} error_bits={:08x}",
            (response >> 9) & 0xf,
            response & (1 << 8) != 0,
            response & 0xfff9_a008
        );
    }
    let dma = pac::DMA2.ch(4); // PAC indices are zero based: DMA2_CHANNEL5.
    defmt::info!(
        "L4 SD DATA dctrl={:08x} remaining_bytes={} dtimer={} mask={:08x} dma_isr={:08x} dma_irq_isr={:08x} dma_cr={:08x} dma_remaining_words={}",
        sd.dctrl().read().0, sd.dcntr().read().0, sd.dtimer().read().0, sd.maskr().read().0,
        pac::DMA2.isr().read().0 & (0xf << 16), DMA_STATUS.load(Relaxed), dma.cr().read().0, dma.ndtr().read().0
    );
}

pub(super) struct Transfer {
    id: u32,
    operation: &'static str,
    command: u8,
    lba: u32,
    blocks: usize,
    started: Instant,
    sd_irqs: u32,
    dma_irqs: u32,
}
impl Transfer {
    pub(super) fn begin(
        operation: &'static str,
        command: u8,
        lba: u32,
        blocks: usize,
        _buffer: usize,
    ) -> Self {
        SD_STATUS.store(0, Relaxed);
        DMA_STATUS.store(0, Relaxed);
        let trace = Self {
            id: SEQUENCE.fetch_add(1, Relaxed).wrapping_add(1),
            operation,
            command,
            lba,
            blocks,
            started: Instant::now(),
            sd_irqs: super::SD_IRQS.load(Relaxed),
            dma_irqs: super::DMA_IRQS.load(Relaxed),
        };
        #[cfg(feature = "sd-explicit-cmd13")]
        if operation == "write" {
            super::post_write::begin(trace.id, command, lba, blocks);
        }
        #[cfg(feature = "sd-trace")]
        defmt::info!(
            "L4 SDIO begin id={} op={} cmd={} lba={} blocks={} buffer={:08x}",
            trace.id,
            operation,
            command,
            lba,
            blocks,
            _buffer
        );
        trace
    }

    pub(super) fn run<T, E: defmt::Format>(
        self,
        future: impl Future<Output = Result<T, E>>,
    ) -> impl Future<Output = Result<T, E>> {
        TransferFuture {
            trace: self,
            future,
            heartbeat: Timer::after_secs(1),
        }
    }

    fn finish<T, E: defmt::Format>(&self, result: &Result<T, E>) {
        #[cfg(feature = "sd-explicit-cmd13")]
        if self.operation == "write" && result.is_ok() {
            // Capture before the RTT end message adds any turnaround time.
            super::post_write::hal_returned();
        }
        let elapsed = self.started.elapsed().as_micros();
        if cfg!(feature = "sd-trace") || result.is_err() || elapsed >= 100_000 {
            defmt::info!("L4 SDIO end id={} op={} cmd={} lba={} blocks={} ok={} elapsed_us={} sd_irqs={} dma_irqs={}",
                self.id, self.operation, self.command, self.lba, self.blocks, result.is_ok(), elapsed,
                super::SD_IRQS.load(Relaxed).wrapping_sub(self.sd_irqs), super::DMA_IRQS.load(Relaxed).wrapping_sub(self.dma_irqs));
        }
        if let Err(error) = result {
            defmt::error!("L4 SDIO failed id={} error={}", self.id, error);
            registers("failed");
        } else if elapsed >= 100_000 {
            registers("slow");
        }
    }
}

struct TransferFuture<F> {
    trace: Transfer,
    future: F,
    heartbeat: Timer,
}
impl<T, E: defmt::Format, F: Future<Output = Result<T, E>>> Future for TransferFuture<F> {
    type Output = Result<T, E>;
    fn poll(
        self: core::pin::Pin<&mut Self>,
        cx: &mut core::task::Context<'_>,
    ) -> Poll<Self::Output> {
        // SAFETY: the inner future and timer are never moved after pinning.
        let this = unsafe { self.get_unchecked_mut() };
        match unsafe { core::pin::Pin::new_unchecked(&mut this.future) }.poll(cx) {
            Poll::Ready(result) => {
                this.trace.finish(&result);
                Poll::Ready(result)
            }
            Poll::Pending => {
                let mut heartbeat = unsafe { core::pin::Pin::new_unchecked(&mut this.heartbeat) };
                if heartbeat.as_mut().poll(cx).is_ready() {
                    let trace = &this.trace;
                    defmt::warn!(
                        "L4 SDIO pending id={} op={} cmd={} lba={} blocks={} elapsed_us={}",
                        trace.id,
                        trace.operation,
                        trace.command,
                        trace.lba,
                        trace.blocks,
                        trace.started.elapsed().as_micros()
                    );
                    registers("pending");
                    heartbeat.set(Timer::after_secs(1));
                    // Register the new timer's wakeup before returning Pending.
                    let _ = heartbeat.as_mut().poll(cx);
                }
                Poll::Pending
            }
        }
    }
}
