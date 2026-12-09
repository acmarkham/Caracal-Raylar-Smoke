//! Investigation diagnostics: fresh status after receive cleanup, restore card
//! Transfer state, and make one non-recursive read retry. No write retries.
use embassy_stm32::{
    pac,
    sdmmc::{
        self,
        sd::{Card, DataBlock, StorageDevice},
    },
};
use embassy_time::{Duration, Instant, Timer};

use super::{commands, diagnostics, Error};

fn state_name(r1: u32) -> &'static str {
    match (r1 >> 9) & 0xf {
        0 => "IDLE",
        1 => "READY",
        2 => "IDENT",
        3 => "STBY",
        4 => "TRAN",
        5 => "DATA",
        6 => "RCV",
        7 => "PRG",
        8 => "DIS",
        _ => "RESERVED",
    }
}

fn status(rca: u16, lba: u32, phase: &str, started: Instant) -> Result<u32, Error> {
    let result = commands::card_status(rca);
    match result {
        Ok(r1) => {
            defmt::info!("L4 SD RECOVERY CMD13 phase={} lba={} fresh=true r1={:08x} current_state={} state={} ready={} error_bits={:08x} at_us={} elapsed_us={}",
                phase, lba, r1, (r1 >> 9) & 0xf, state_name(r1), r1 & (1 << 8) != 0,
                r1 & commands::R1_ERRORS, Instant::now().as_micros(), started.elapsed().as_micros());
            Ok(r1)
        }
        Err(error) => {
            defmt::error!(
                "L4 SD RECOVERY CMD13 failed phase={} lba={} elapsed_us={} error={}",
                phase,
                lba,
                started.elapsed().as_micros(),
                error
            );
            Err(error)
        }
    }
}

async fn prepare(card: &StorageDevice<'_, '_, Card>, lba: u32, phase: &str) -> Result<(), Error> {
    let started = Instant::now();
    // Capture cleanup's last command BEFORE the new CMD13 overwrites it.
    let cleanup_command = pac::SDMMC1.cmdr().read().cmdindex();
    let mut r1 = status(card.card().rca, lba, phase, started)?;
    if r1 & commands::R1_ERRORS != 0 {
        // Controlled test: a first CMD13 may report the preceding read's
        // latched error. Ask once more instead of immediately abandoning the
        // read retry. The second response must pass the normal status checks.
        let first = r1;
        r1 = status(card.card().rca, lba, "after_error_response", started)?;
        defmt::info!("L4 SD RECOVERY CMD13 error_recheck lba={} phase={} first_r1={:08x} second_r1={:08x} first_error_bits={:08x} second_error_bits={:08x} generic_error_bit19_cleared={} max_rechecks=1",
            lba, phase, first, r1, first & commands::R1_ERRORS, r1 & commands::R1_ERRORS,
            first & (1 << 19) != 0 && r1 & (1 << 19) == 0);
    }
    defmt::info!(
        "L4 SD RECOVERY after_cleanup lba={} hal_last_cmd={} dctrl={:08x} dma_enabled={}",
        lba,
        cleanup_command,
        pac::SDMMC1.dctrl().read().0,
        pac::DMA2.ch(4).cr().read().en()
    );
    let mut stopped = false;
    loop {
        if r1 & commands::R1_ERRORS != 0 {
            return Err(Error::CardStatus(r1));
        }
        let state = (r1 >> 9) & 0xf;
        if state == 4 && r1 & (1 << 8) != 0 {
            break;
        }
        if matches!(state, 5 | 6) && !stopped {
            let stop = commands::stop_transmission()?;
            stopped = true;
            defmt::warn!("L4 SD RECOVERY CMD12 lba={} r1={:08x} current_state={} state={} ready={} elapsed_us={}",
                lba, stop, (stop >> 9) & 0xf, state_name(stop), stop & (1 << 8) != 0, started.elapsed().as_micros());
            if stop & commands::R1_ERRORS != 0 {
                return Err(Error::CardStatus(stop));
            }
        } else if !matches!(state, 4 | 5 | 6 | 7) {
            return Err(Error::CardStatus(r1));
        } else {
            Timer::after_millis(1).await;
        }
        if started.elapsed() >= Duration::from_secs(1) {
            return Err(Error::ReadRecovery(
                "card did not return to TRAN/ready within 1 s",
            ));
        }
        r1 = status(card.card().rca, lba, "wait_transfer", started)?;
    }
    // A timed-out receive can leave stale FIFO words. The HAL has already
    // disabled receive/DMA. Drain only RX data, with a strict 32-word limit.
    let sd = pac::SDMMC1;
    if sd.dctrl().read().dten() || sd.dctrl().read().dmaen() || pac::DMA2.ch(4).cr().read().en() {
        return Err(Error::ReadRecovery("host data/DMA path remains enabled"));
    }
    let mut drained = 0u32;
    while sd.star().read().rxdavl() && drained < 32 {
        let _ = sd.fifor().read();
        drained += 1;
    }
    if sd.star().read().rxdavl() {
        return Err(Error::ReadRecovery("receive FIFO did not drain"));
    }
    defmt::info!(
        "L4 SD RECOVERY ready lba={} cmd12_sent={} fifo_words_drained={} elapsed_us={}",
        lba,
        stopped,
        drained,
        started.elapsed().as_micros()
    );
    Ok(())
}

pub(super) async fn retry_read(
    card: &mut StorageDevice<'_, '_, Card>,
    lba: u32,
    blocks: &mut [DataBlock],
) -> Result<(), Error> {
    if let Err(error) = prepare(card, lba, "after_read_timeout").await {
        defmt::error!(
            "L4 SD RECOVERY failed lba={} stage=prepare error={} original_timeout_preserved=true",
            lba,
            error
        );
        return Err(error);
    }
    defmt::warn!(
        "L4 SD RECOVERY retry_begin lba={} blocks={} command=CMD17 attempt=1 max_attempts=1",
        lba,
        blocks.len()
    );
    // Refill the entire original buffer. A multi-sector request is retried as
    // consecutive CMD17s, beginning with exactly the original LBA.
    for (offset, block) in blocks.iter_mut().enumerate() {
        let retry_lba = lba.checked_add(offset as u32).ok_or(Error::OutOfRange)?;
        let trace = diagnostics::Transfer::begin(
            "read_retry",
            17,
            retry_lba,
            1,
            block as *mut DataBlock as usize,
        );
        let result = trace.run(card.read_block(retry_lba, block)).await;
        if let Err(error) = result {
            defmt::error!("L4 SD RECOVERY retry_failed lba={} error={} retry_exhausted=true original_timeout_preserved=true", retry_lba, error);
            if matches!(error, sdmmc::Error::Timeout | sdmmc::Error::SoftwareTimeout) {
                // Observe the retry's actual final card state too, and clean
                // up if possible. Never recurse or issue another read retry.
                if let Err(cleanup_error) = prepare(card, retry_lba, "after_retry_timeout").await {
                    defmt::error!(
                        "L4 SD RECOVERY final_cleanup_failed lba={} error={}",
                        retry_lba,
                        cleanup_error
                    );
                }
            }
            return Err(Error::Sd(error));
        }
    }
    defmt::info!(
        "L4 SD RECOVERY retry_succeeded lba={} blocks={} fault_avoided=true",
        lba,
        blocks.len()
    );
    Ok(())
}
