//! Bounded SDMMC v1 R1 commands, used only under L4Sd's exclusive ownership
//! after Embassy has released its transfer. No clock or DMA configuration changes.
use embassy_stm32::{pac, sdmmc};
use embassy_time::{Duration, Instant};

use super::Error;

pub(super) const R1_ERRORS: u32 = 0xfff9_a008;
const COMMAND_BUDGET: Duration = Duration::from_millis(10);

pub(super) fn card_status(rca: u16) -> Result<u32, Error> {
    command(13, u32::from(rca) << 16)
}

pub(super) fn stop_transmission() -> Result<u32, Error> {
    // CMD12 has an R1b response. The caller polls CMD13 afterwards to wait
    // for the end of card busy, rather than treating this response as ready.
    command(12, 0)
}

fn command(command: u8, argument: u32) -> Result<u32, Error> {
    let sd = pac::SDMMC1;
    let started = Instant::now();
    while {
        let status = sd.star().read();
        status.cmdact() || (command != 12 && (status.rxact() || status.txact()))
    } {
        if started.elapsed() >= COMMAND_BUDGET {
            return Err(Error::Sd(sdmmc::Error::SoftwareTimeout));
        }
    }
    // Preserve data flags for diagnostics; clear only command-completion flags.
    sd.icr().write(|w| {
        w.set_ccrcfailc(true);
        w.set_ctimeoutc(true);
        w.set_cmdrendc(true);
        w.set_cmdsentc(true);
    });
    sd.argr().write(|w| w.set_cmdarg(argument));
    sd.cmdr().write(|w| {
        w.set_cmdindex(command);
        w.set_waitresp(1); // v1 short response with CRC, matching Embassy.
        w.set_cpsmen(true);
    });
    loop {
        let status = sd.star().read();
        if status.ctimeout() {
            return Err(Error::Sd(sdmmc::Error::Timeout));
        }
        if status.ccrcfail() {
            return Err(Error::Sd(sdmmc::Error::Crc));
        }
        if status.cmdrend() {
            let received_command = sd.respcmdr().read().respcmd();
            if received_command != command {
                return Err(Error::UnexpectedResponse(received_command));
            }
            return Ok(sd.respr(0).read().0);
        }
        if started.elapsed() >= COMMAND_BUDGET {
            return Err(Error::Sd(sdmmc::Error::SoftwareTimeout));
        }
    }
}
