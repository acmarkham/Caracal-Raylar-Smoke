# Aardwolf application

`apps/aardwolf` is the single application for U5 Raylar and L4 Evo. It contains
the shared behavior and both board compositions, formerly in `aardwolf_common`.
The separate U5 and L4 application forks have been retired. Historical L4
validation reports are retained under [`docs/aardwolf_l4`](../../docs/aardwolf_l4/README.md).

Build **both** firmware variants:

```powershell
rtk proxy python scripts/build_aardwolf.py
```

The existing firmware entry point also builds both, and the default VS Code
build task is **Build Aardwolf (U5 + L4)**:

```powershell
rtk proxy powershell -ExecutionPolicy Bypass -File scripts/firmware.ps1 aardwolf -BuildOnly
```

Use `--offline` (PowerShell `-Offline`) when dependencies are already cached.
The builder invokes Cargo separately for each board with exactly one HAL chip
feature and the matching Rust target. It saves `aardwolf-u5.elf/.bin` and
`aardwolf-l4.elf/.bin` under a unique directory in
`target/aardwolf/firmware/`. `latest.json` identifies both artifacts,
their features, GPS mode, chips, source Git identity and SHA-256 hashes. It is
updated only after all requested images build successfully. Cargo executable
paths come from that invocation's artifact messages, not a guessed stale path.

`cargo build` alone cannot compile one chip-selected HAL for two architectures
in one resolution. Use the dual builder for ordinary firmware builds. Advanced
single-target commands are:

```powershell
rtk cargo build -p aardwolf --release --target thumbv8m.main-none-eabihf --features board-u5
rtk cargo build -p aardwolf --release --target thumbv7em-none-eabihf --features board-l4
```

Install the two Rust targets and `cargo-binutils`/LLVM tools first. The Python
builder works independently of PowerShell. Never enable both board features or
build the mixed-board workspace as a single firmware invocation.

The editor checks the common U5 profile as the upstream development view;
the default build task checks both physical targets. To inspect active L4-only
code in rust-analyzer, select the L4 target and `board-l4` feature together.

U5 audio uses MDF hardware CIC, reshape /4 and high-pass filtering at every
supported rate (2, 4, 8, 16, 32, 48 and 96 kHz). DMA PCM is already at the
requested rate; software FIR decimation and software DC blocking are removed.
The hardware HPF corner is 0.000625 times the output rate (1.25–60 Hz).
Lower rates use supported lower PDM clock bands. L4 supports direct 16 and 32 kHz
DFSDM hardware decimation with no software audio filters.

## Agreed feature merge

| Behavior | U5 Raylar | L4 Evo |
| --- | --- | --- |
| Capture | MIC1â€“MIC6 at 16 kHz | One or four published channels from DFSDM at 16 or 32 kHz, selected at startup or by schedule |
| Reference | MIC1 lossless signed-32-bit mono FLAC | Same; the ADC's 24 significant bits remain right-justified in the signed word |
| Companions | Five channels, cheap CRCL v2 | Three channels for quad; no companion for mono |
| CRCL policy | Independent rounded shift, temporal Rice, 10 retained bits, minimum shift 6 | Same |
| FLAC/CRCL blocks | 2048 samples / 1024 frames | 256 / 256, explicitly retained for RAM |
| File rotation | Paired minute-long files plus concurrent syslog | Same |
| Known forward audio loss | Aligned silence in all channels; gap ranges logged | Same |
| Hard write/capture failures | Existing error/supervision path | Existing latched red LED/error buzzer |
| Radio, inertial sensors, battery management | Existing U5 composition | Compiled out of the composition |
| GPS | Existing U5 transport/PPS/power wiring | Existing u-blox autodetection, chained capture and software standby |
| Clock default | Real GPS/PPS and shared calibration | Same |

Silence recovery is enabled by default on both. `strict-audio` exists for explicit
regression comparison. An unquantified hardware epoch change still closes the
current prefix; known missing packet times and reader retention losses are
filled. Hardware DMA/filter errors do not become successful SD writes.
The U5 acquisition driver still decides when its hardware requires a restart;
the common publisher repairs known forward packet gaps without hiding those
driver diagnostics.

Synthetic time is an explicit laboratory feature, with unknown UTC quality:

```powershell
rtk proxy python scripts/build_aardwolf.py --local-time
```

U5 still applies its battery/energy policy in this mode. Use the explicit
`--u5-features bench-external-power` only for the existing bench bypass. Normal
images always retain real GPS and battery gating. The L4 fixture bench is:

```powershell
rtk proxy python scripts/build_aardwolf.py --l4-features bench-glitches
rtk proxy python apps/aardwolf/tools/capture_l4.py glitches --mode bench --timeout-seconds 500
rtk proxy python apps/aardwolf/tools/verify_l4_fixture.py apps/aardwolf/evidence/glitches.log --flac target/flac-tools/flac-1.5.0-win/Win64/flac.exe
```

It injects a DMA-consumer pause and a long audio append, verifies two full pairs
and syslog after a fresh mount, and exports a codec fixture. Production U5 is
still built normally by that command; only L4 receives the bench flags.

The PowerShell firmware runner requires `-Board l4` or `-Board u5` to flash the
selected common image after building both. `-NoBuild` verifies the saved ELF hash
and rejects a GPS mode mismatch. For L4 monitoring, the dedicated capture tool
uses graceful probe shutdown and freezes the exact ELF before opening USB.

## Where changes belong

- `settings.rs`: shared codec, failure, rotation, reserve and GPS quality policy.
- `profile.rs`: physical capabilities and RAM-dependent block sizes.
- `recording.rs`: shared paired-session setup, silence accounting and gap ranges.
- `capture.rs`: shared timed-packet publication and measured-gap insertion.
- `cpu.rs`: one executor-union CPU measurement and trace-hook implementation.
- `policy.rs`: common upstream Aardwolf minute, storage, UI and energy rules.
- `boards/u5/`, `boards/l4/`: owned clocks, pins, DMA transport, GPS transport,
  storage backends, hardware supervision and diagnostic sinks. These are
  compiled inside the same app.

The U5 radio/energy supervisor and L4's smaller fault-latched supervisor retain
their hardware-specific task composition. New common recording behavior belongs
in the shared modules above, rather than another copy inside both adapters.
The service crates continue to own codecs, containers, time estimation, GPS
management, logging and filesystem services.

Both common firmware variants also load persistent UTC RPC schedules from
`/config.caracal` on the SD card. L4's `audio.channel_count` selects mono (`1`)
or quad (`4`) FLAC at 16 or 32 kHz; no compile-time mono feature is required.
`audio.sampling_rate_hz` selects `16000` or `32000` in the same image.
Production L4 uses 2 KiB per SD stream, compact GPS state and 5120 retained
PCM scalars. See the [2026-12-04 reference](../../docs/aardwolf-reference-20261204.md)
for the supported matrix, memory policy and exact archived firmware.
See the [minute-cycle configuration](../../docs/scheduler/l4-minute/config.caracal).
The L4 bench card-detect bypass can be used with real GPS; simulated time must
be selected separately with `scheduler-sd-test`.
See the [scheduler service](../../crates/services/scheduler/README.md)
for configuration examples, limits, canonical checksums, GPS gating and current
live capture-control capabilities. See the [scheduler test report](../../docs/scheduler/TESTING-20261202.md)
for synthetic-clock builds, LED/beeper RPCs, test results and device failures.

Portable checks use profiles without enabling a chip HAL:

```powershell
rtk cargo test -p aardwolf --lib --target x86_64-pc-windows-msvc --locked --offline
rtk cargo test -p aardwolf --lib --features profile-l4 --target x86_64-pc-windows-msvc --locked --offline
rtk cargo test -p aardwolf --lib --features strict-audio --target x86_64-pc-windows-msvc --locked --offline
```

Firmware defaults to the agreed paired profile; the retired compile-time
mono/WAV reference modes are unsupported. See the historical [validation](VALIDATION-20261127.md) and
the [common-app ADR](../../SpecAndDesign/Platform/ADR-AARDWOLF-COMMON-001.md).

## Scheduled rate and channel changes

Both targets accept `audio.set_sampling_rate(...)` and
`audio.set_channel_count(...)` in schedule RPC chains. Each actual format change
finishes the current files, stops capture, resets the PCM timeline, rebuilds the
readers/codecs using the existing buffers, and restarts the hardware filters.
A new file starts even if the normal rotation period has not expired. Mono
records MIC1 FLAC; four/six-channel capture records MIC1 FLAC plus its CRCL
companion. Recording encoding remains fixed to FLAC on both targets.

Use `audio.set_enabled(false)` in each recording state's `exit_rpc`, then set
the destination rate and channel count before `audio.set_enabled(true)` in its
`entry_rpc`. The owner applies the final queued request asynchronously after
finishing any SD operation. This deliberately permits a short capture gap.
The off/on edge is retained even when both RPC chains run in one scheduler poll.
Identical rate/channel assignments alone do not interrupt capture.

U5 supports mono at 2, 4, 8, 16, 32, 48 and 96 kHz, and four/six channels at
2, 4, 8 and 16 kHz. L4 supports one/four channels at 16 and 32 kHz. Unsupported
values are rejected. Disable before staging a combination whose intermediate
rate/channel pair exceeds the board budget; enabling validates the final pair.
All rates use hardware MDF/DFSDM filtering without software decimation or HPF.

Copy [the shared transition-test configuration](../../docs/scheduler/dynamic-audio/config.caracal)
to `/config.caracal` on either board's SD card. Each minute repeats four UTC
slots of 15 seconds: 32 kHz mono, 16 kHz quad, 32 kHz mono, then audio disabled.
It changes files within the normal 60-second rotation period and exercises
exit/entry off/on actions, rate changes, channel changes and paused capture.
The configuration uses normal GPS gating; no laboratory clock is enabled.
The schedule's existing command-byte limit still applies.

Build without connecting or flashing a board:

```powershell
rtk proxy python scripts/build_aardwolf.py --offline
```

The build writes both ELF/BIN pairs and their hashes to the manifest named by
`target/aardwolf/firmware/latest.json`. Host regressions exercise the real
schedule adapter across an hour boundary and repeated recorder reconstruction
before a one-hour rotation, checking final FLAC rates/sample counts and CRCL
companions. Hardware transition timing and long-duration SD/DMA behavior still
require board testing.

## L4 SD fault diagnostics

Build an L4 image with filesystem operation summaries, SDMMC/DMA error
snapshots, and a one-second progress report for pending block transfers:

```powershell
rtk proxy python scripts/build_aardwolf.py --board l4 --l4-features sd-diagnostics --offline
```

Use `--l4-features sd-trace` instead to include every block transfer's start/end
and every syslog append. Both levels use INFO messages, so the repository's
`DEFMT_LOG=info` setting includes them. Without these features, full error
chains and rejected buffer/range/write checks are still reported, while
register sampling, timers, and successful-operation traces are omitted.

Program the exact `aardwolf-l4.elf` in the directory printed by the builder
(also recorded in `target/aardwolf/firmware/latest.json`):

```powershell
rtk proxy probe-rs run --chip STM32L476RGTx --probe 0483:3748 --speed 100 --verify --preverify --non-interactive --no-catch-reset --no-catch-hardfault --target-output-file l4-sd-trace-defmt.txt <build-directory>/aardwolf-l4.elf
```

`L4 FS` identifies initialization, mounting, syslog inspection/open, append,
flush, checkpoint, and close. Errors retain the complete service/exFAT/device
chain. Accepted syslog bytes include data still buffered in RAM; they are not
proof that a checkpoint succeeded. The first periodic checkpoint is ten
seconds after the logging session starts.

`L4 SDIO` identifies the physical card LBA (including partition offset),
transfer sequence, primary command (CMD17 single-sector reads, CMD18 multi-sector reads, CMD24 single-sector writes,
CMD25 multiple-sector writes), buffer address, elapsed time, and IRQ counts.
`L4 SD REGS` and `L4 SD DATA` report live controller registers and SD/DMA flags
ORed across that transfer's interrupts before Embassy can clear them.
`respcmd` identifies the latest response, which can be CMD12 or CMD13 after
the primary data command. R1 state 4 is Transfer, 7 is Programming;
`ready=false` with CMD13 and `SoftwareTimeout` points to the card-ready wait.
CRC/timeouts/underruns with an error chain containing `Filesystem(Io(...Sd(...)))`
locate the failure below exFAT. A filesystem error such as `InvalidAllocation`
without an SDIO error points to filesystem bookkeeping or on-card metadata.

Snapshots read registers without clearing flags, reading the data FIFO,
issuing extra card commands, retrying writes, or changing timeouts. Pending
reports require the HAL to yield; a synchronous CMD13 polling loop can only
be reported after it returns. Trace traffic changes timing and RTT can drop
messages, so use `sd-diagnostics` for a quieter comparison after the first
capture. Diagnostic output goes to RTT, independent of syslog.

For the controlled CMD24 write test, build with
`--l4-features sd-trace,sd-single-block-writes`. Each multi-sector write
is split into sequential single-sector CMD24 transfers; the trace and counters
report each sector separately. The boot log identifies this test mode.
Omit sd-single-block-writes to restore multi-sector CMD25 writes.

For explicit post-write CMD13 polling, add `sd-explicit-cmd13` to the
L4 features, retaining `sd-trace,sd-single-block-writes` for this comparison.
The HAL already polls CMD13 internally for READY_FOR_DATA; this experiment
leaves that loop unchanged and adds a separate CMD13 loop after it returns.
Each added response logs raw R1, state, ready, error bits, and elapsed time
from the IRQ-observed DATAEND and from HAL return. DATAEND/DBCKEND times are
captured before IRQ flags are cleared; missing observations print None.
The HAL_RETURN record captures its final response before RTT formatting.
These captured records are printed after issuing the first extra CMD13,
so their output order is distinct from their recorded timestamps.
Every explicit CMD13 is logged; intermediate internal HAL polls are not.
The first extra poll has no deliberate delay. Busy responses are followed
by a 1 ms wait, with a 1 s polling budget and a 10 ms command watchdog.
Only state 4 with ready=true and no R1 error admits the next I/O operation.
CRC/command/status errors stop the operation. Read/write clocks, hardware
data timeout, and data-transfer commands retain the preceding test settings.

For the 12 MHz SD-clock comparison, add `sd-clock-12mhz` while retaining
the CMD24/CMD13 test features. The selected rate also sets DTIMER to
12,000,000 cycles, preserving the 1 s hardware data timeout. The boot log
identifies the requested bus rate; with the 48 MHz L4 SDMMC kernel,
CLKCR should read 0x902 (four-bit mode, divider 2). Omit this feature
to restore 24 MHz and the 24,000,000-cycle timeout.

For the 4 MHz comparison, select `sd-clock-4mhz` instead of
`sd-clock-12mhz`, retaining the CMD24/CMD13 test features. DTIMER is
4,000,000 cycles for the same 1 s data timeout. The expected four-bit
CLKCR is 0x90a (48 MHz kernel, divider 10); boot reports bus_hz=4000000.
The two SD clock test features are mutually exclusive.

During the investigation, `sd-diagnostics` also enables read-timeout
recovery diagnostics at every SD clock rate. After the HAL receive cleanup,
a fresh CMD13 response is logged with `phase=after_read_timeout`, raw R1,
CURRENT_STATE, state name, ready, and error bits. This response is distinct
from the original CMD17 response. The last command left by HAL cleanup is
reported too, since the HAL can itself issue CMD12 during error cleanup.
DATA/RCV states trigger one CMD12, followed by fresh CMD13 polls until
TRAN/ready. PRG or TRAN/not-ready is polled without an initial CMD12.
Recovery is bounded to 1 s, with 10 ms command watchdogs. After confirming
the host receive/DMA paths are disabled, up to 32 stale RX FIFO words are
drained. Each sector of the original read is retried once with CMD17,
starting at the original LBA and using the original buffer. A successful
retry resumes the filesystem operation; recovery/retry failure preserves
the original timeout for the fault handler. A retry timeout receives its
own fresh-status/cleanup diagnostic, with no second read retry. No writes
are replayed, and the existing clock and data timeout settings are retained.

If the first post-timeout CMD13 reports any R1 error bits, issue one more
CMD13 immediately, logging `phase=after_error_response` and both raw
responses in an `error_recheck` record. The comparison explicitly reports
whether generic ERROR (R1 bit 19) cleared. The second response controls
recovery and the existing single read retry; persistent errors still
preserve the original timeout. Status rechecks are bounded to one per
recovery sequence and do not add another read retry.

## Safe SD removal

On U5, briefly press and release USER after startup. The scheduler stops issuing
commands, the recorder finalizes its MIC1 FLAC and CRCL companion (or mono FLAC),
and microphone capture stops. The system log is drained, flushed and closed,
the filesystem is unmounted, and SD power is disabled. Only then does the device
beep once (1600 Hz, 200 ms) and flash all green/blue LEDs together at 2 Hz; both
red LEDs remain off. Wait for that indication before removing the card.

Card removal and insertion are debounced for 60 ms. After a detected removal
followed by insertion, the MCU performs a clean reset. Startup reads
/config.caracal again, including any changed configuration or schedule. If
the card is left inserted, the device resets after one minute from readiness.
Once removal is detected, there is no timeout until the card is reinserted.
A failed audio or log close prevents the ready beep. Removing the card before
readiness follows the storage fault path.

L4 includes the shutdown and ready-state handling, but its button trigger is
pending by request. The Evo SW1 connects only to the STM32L476 dedicated BOOT0
pin, which is unavailable as a runtime GPIO; pressing BOOT does not request safe
removal in this image. See ST DS10198 and ADR-L4-005. No alternate GPIO is enabled.

Test U5 while recording, while waiting for a minute boundary, and during a
scheduled disabled interval. Check that the current FLAC/CRCL files decode after
removal; swap in a card with a changed /config.caracal and verify the new
settings after reset. Also test leaving the card untouched for a minute, and
leaving it absent for longer than a minute before reinsertion. Repeat the cycle.
Host tests cover shutdown acknowledgement, timeout boundaries, debounce and
waiting indefinitely while absent; physical button/socket and recorded-file
validation still require the board.

## GNSS recovery after first calibration

Both boards retain calibrated holdover and continue recording through GNSS errors.
Eight UART/checksum/overflow errors, 30 seconds without valid UART while tracking,
or activity after standby settling request recovery, with at least 30 seconds
between attempts. Recovery drives GPS_EN low for 500 ms, drains UART, enables
the receiver and retries. L4 uses PB4 and reruns baud/profile detection; U5
retains its fixed 9600-baud profile. Pending parser and UTC/PPS pairing state
is discarded. PPS alone never supplies UTC. Failed recovery retries non-fatally.
Normal duty cycling retains the rail and uses software standby.

Warnings and non-storage fault latches attempt syslog logging. L4 attempts a
final drain for asynchronous non-storage latches. Panics retain a checksummed
RAM breadcrumb for syslog replay after reset, cleared after checkpoint. This
is best effort: SD faults prevent writes and power loss loses retained RAM.
Initial calibration/profile admission is still required. Validate on hardware
with bad/missing UART after calibration, continuing PPS, GPS_EN timing,
reacquisition, uninterrupted recording and panic replay after reset.
