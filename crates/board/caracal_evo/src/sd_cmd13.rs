//! Opt-in post-write CMD13 test, separate from Embassy's existing internal
//! ready-bit polling. All register access stays under L4Sd's exclusive owner.
//! The HAL has finished and disabled its data/DMA paths before we issue CMD13.
use core::cell::Cell;
use embassy_stm32::pac;
use embassy_sync::blocking_mutex::{raw::CriticalSectionRawMutex, Mutex};
use embassy_time::{Duration, Instant, Timer};

use super::Error;

const READY: u32 = 1 << 8;
const R1_ERRORS: u32 = super::commands::R1_ERRORS;
const BUDGET: Duration = Duration::from_secs(1);

#[derive(Clone, Copy)]
struct Capture {
    id: u32,
    command: u8,
    lba: u32,
    blocks: usize,
    dataend: Option<Instant>,
    dbckend: Option<Instant>,
    hal_return: Option<Instant>,
    hal_respcmd: u8,
    hal_r1: u32,
}
static CAPTURE: Mutex<CriticalSectionRawMutex, Cell<Option<Capture>>> = Mutex::new(Cell::new(None));

pub(super) fn begin(id: u32, command: u8, lba: u32, blocks: usize) {
    CAPTURE.lock(|cell| {
        cell.set(Some(Capture {
            id,
            command,
            lba,
            blocks,
            dataend: None,
            dbckend: None,
            hal_return: None,
            hal_respcmd: 0,
            hal_r1: 0,
        }))
    });
}

// Timestamp the IRQ observation, not the later task wakeup or RTT formatting.
// No RTT formatting inside the interrupt handler.
pub(super) fn interrupt(status: u32) {
    if status & ((1 << 8) | (1 << 10)) == 0 {
        return;
    }
    let observed = Instant::now();
    CAPTURE.lock(|cell| {
        if let Some(mut capture) = cell.get() {
            if status & (1 << 8) != 0 && capture.dataend.is_none() {
                capture.dataend = Some(observed);
            }
            if status & (1 << 10) != 0 && capture.dbckend.is_none() {
                capture.dbckend = Some(observed);
            }
            cell.set(Some(capture));
        }
    });
}

pub(super) fn hal_returned() {
    let returned = Instant::now();
    let sd = pac::SDMMC1;
    let response_command = sd.respcmdr().read().respcmd();
    let response = sd.respr(0).read().0;
    CAPTURE.lock(|cell| {
        if let Some(mut capture) = cell.get() {
            capture.hal_return = Some(returned);
            capture.hal_respcmd = response_command;
            capture.hal_r1 = response;
            cell.set(Some(capture));
        }
    });
}

fn since(reference: Option<Instant>, at: Instant) -> Option<u64> {
    reference.map(|instant| at.saturating_duration_since(instant).as_micros())
}

pub(super) async fn poll_ready(rca: u16) -> Result<(), Error> {
    let capture = CAPTURE.lock(|cell| cell.take());
    let capture = match capture {
        Some(capture) => capture,
        None => {
            defmt::error!("L4 CMD13 missing write observation");
            return Err(Error::Sd(embassy_stm32::sdmmc::Error::SoftwareTimeout));
        }
    };
    let started = Instant::now();
    let mut polls = 0u32;
    loop {
        if polls != 0 && started.elapsed() >= BUDGET {
            defmt::error!(
                "L4 CMD13 busy timeout id={} polls={} elapsed_us={}",
                capture.id,
                polls,
                started.elapsed().as_micros()
            );
            return Err(Error::Sd(embassy_stm32::sdmmc::Error::SoftwareTimeout));
        }
        // The first explicit poll has no deliberate delay. Format the captured
        // DATAEND/HAL-return lines afterwards to avoid delaying that first poll.
        let issued = Instant::now();
        let result = super::commands::card_status(rca);
        let received = Instant::now();
        polls += 1;
        if polls == 1 {
            defmt::info!(
                "L4 WRITE DATAEND id={} cmd={} lba={} blocks={} irq_at_us={} dbckend_irq_at_us={}",
                capture.id,
                capture.command,
                capture.lba,
                capture.blocks,
                capture.dataend.map(|at| at.as_micros()),
                capture.dbckend.map(|at| at.as_micros())
            );
            defmt::info!("L4 WRITE HAL_RETURN id={} at_us={} since_dataend_us={} last_respcmd={} last_r1={:08x} state={} ready={}",
                capture.id, capture.hal_return.map(|at| at.as_micros()),
                capture.hal_return.and_then(|at| since(capture.dataend, at)),
                capture.hal_respcmd, capture.hal_r1, (capture.hal_r1 >> 9) & 0xf, capture.hal_r1 & READY != 0);
        }
        let r1 = match result {
            Ok(r1) => r1,
            Err(error) => {
                defmt::error!("L4 CMD13 failed phase=post_hal_return id={} poll={} since_dataend_us={} error={}",
                    capture.id, polls, since(capture.dataend, received), error);
                super::diagnostics::registers("cmd13_failed");
                return Err(error);
            }
        };
        let state = (r1 >> 9) & 0xf;
        let ready = r1 & READY != 0;
        let errors = r1 & R1_ERRORS;
        defmt::info!("L4 CMD13 phase=post_hal_return id={} poll={} r1={:08x} state={} ready={} error_bits={:08x} issued_since_dataend_us={} since_dataend_us={} since_hal_return_us={} command_us={}",
            capture.id, polls, r1, state, ready, errors,
            since(capture.dataend, issued), since(capture.dataend, received),
            since(capture.hal_return, received), received.duration_since(issued).as_micros());
        if errors != 0 {
            return Err(Error::CardStatus(r1));
        }
        if state == 4 && ready {
            return Ok(());
        }
        Timer::after_millis(1).await;
    }
}
