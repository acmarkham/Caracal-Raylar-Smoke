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

Production L4 uses PC2/AF6 push-pull, no pulls and low GPIO slew. CKOUT comes
from 80 MHz SYSCLK: /40 = 2 MHz at 16 kHz PCM (Sinc4, FOSR=125, IOSR=1,
right shift=5); /50 = 1.6 MHz at 32 kHz PCM (Sinc4, FOSR=50, IOSR=1,
right shift=0). Both rates are exact; 2 MHz cannot divide to 32 kHz in hardware.
Scheduled changes stop capture before changing clock and filters. Metadata
records the selected PDM clock and scale. Full-scale magnitudes are 7,629,394
at 16 kHz and 6,250,000 at 32 kHz; raw amplitude scales therefore differ.
L4 card-detect is advisory: absent indications warn while SD initialization
and I/O continue. Actual SD communication/filesystem failures remain fatal.
U5 audio and card-detect behavior are unchanged.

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
| GPS | Existing U5 transport/PPS/power wiring | Existing u-blox autodetection, chained capture and GPS_EN power cycling |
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

Audio streams (FLAC, CRCL and WAV) reserve a conservative ten-second byte
window, including codec overhead. Every ten seconds of available UTC, the next
stream write checkpoints complete buffered sectors, updates the valid written
length and replenishes the reservation. Allocation is persisted before it is
used; writes inside a reservation need no allocation bitmap updates. Storage
admission includes the extra live windows and retains the syslog reserve.

Active files may display the reserved size. Normal rotation, scheduled stop and
safe card removal finalize headers, write the buffered tail, restore the exact
file size and free unused clusters (including fragmented tails). On U5, press
USER and wait for the safe indication / SD SAFE ready log before removal: the
recorder must finish these closes successfully before syslog closes, the card
is unmounted and power is removed. A close failure prevents the ready signal.
An interrupted recording can retain its last published oversized reservation;
preallocation does not make exFAT metadata updates atomic against power loss.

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

## L4 M8 and M10 GPS time policy

L4 M8/M10 now starts from valid GPS week/ToW and captured GPS-grid PPS without
requiring a location fix or native UTC resolution. It applies a documented fixed
18-second GPS-to-UTC offset, supplies UBX-MGA-GPS-UTC assistance, and logs raw
GPS epochs with the applied offset every 30 seconds while awake. The volatile
pulse/output profile is verified and restored after wake; the original 2048-byte
UART RX ring is retained. L4 requires tAcc strictly below 10,000,000 ns before
using time or supplying GPS epoch aiding. Exactly 10 ms and the observed
20.02 ms epochs are rejected. M7 NMEA also requires a recent qualified NAV-PVT
with tAcc below 10 ms. U5 is unchanged.

The normal L4 build uses GPS_EN hardware cycling, without gps-cyclic. Every
startup/wake restores and verifies full-power 1 Hz navigation, including after
a previous cyclic-mode session.

Every captured L4 PPS edge emits a `gps_pps` record with its hardware sequence,
monotonic microseconds, capture ticks, raw interval, IRQ age and GPS validity
flags. Logging runs during initial discovery and recovery, even before time is
valid. RTT records start immediately; syslog records start once the SD log is
open. Match these records to `gps_time_join` using capture ticks. UART reception
remains interrupt-buffered; DFSDM keeps its existing DMA channels.

See [the policy and rationale](../../docs/gnss-gps-time-20261211.md) for the
adopted CGPM decision, precise admission checks, aiding fields, post-hoc alignment
records and hardware validation procedure.

## L4 M10 acquisition diagnostics

The normal L4 image writes `GNSS DIAG` records to `/syslog.txt` and defmt/RTT
through initial clock calibration, including after UTC/PPS acquisition and
during SD recording. MON-SPAN (including PGA) and MON-RF (including AGC/noise)
keep their four-second polling cadence. Diagnostics stop once calibration is
locked and this tracking window has a newly accepted anchor. Each hardware wake
starts a fresh
acquisition window, including while recording continues in holdover. Recovery
also restarts acquisition diagnostics. Power-off sends no diagnostic polls.
U5 does not enable these diagnostics.

- MON-SPAN and MON-RF are polled about every four seconds, one second apart.
  SPAN records center/span/resolution, PGA gain and the exact strongest bin.
  `SPAN32 max8_qdb_hex` contains 32 two-digit hex values: the maximum of each
  consecutive group of eight original bins, in quarter-dB units. This is a
  reduced spectrum that preserves narrow peaks, rather than a raw dump.
- NAV-SAT and NAV-SIG run every 16 seconds. Replies produce an aggregate and
  at most two detail records, rotating through all entries. NAV-STATUS and
  NAV-PVT add TTFF, fix/UTC validity and accuracy information.
- RXM-SFRBX is event driven, enabled in RAM for eight seconds in every 32.
  The window avoids the large SAT/SIG polls. Summaries count decoded subframes
  by constellation and report GPS LNAV subframe IDs as a bit mask. Zero counts
  mean no subframes were observed in that sampling window. No navigation-word
  dumps are emitted. On calibrated PPS acquisition the stream is disabled; RAM readback
  verifies this, with at most three OFF/readback attempts.
- CFG-HW-RF_LNA_MODE is read from RAM once per acquisition, retried every
  16 seconds until received. NORMAL/LOWGAIN/BYPASS are reported. Diagnostics
  leave antenna/LNA/bias/navigation settings unchanged; only the volatile
  SFRBX UART output is temporarily enabled. No BBR/flash settings are written.

There is at most one extra acquisition request per second, no catch-up burst
after stalls, and at most four decoded data records per second. Small
window/lifecycle/ACK summaries are additional. Records fit the existing
192-byte limit; the eight-entry queue and logging loss counters remain.
`unanswered_mask` bits 0..6 mean SPAN, RF, SAT, SIG, STATUS, LNA and PVT:
nonzero bits identify requests awaiting a usable reply. Malformed/suppressed
counters expose parser failures and log rate limiting. NAK reports unsupported
requests.

The L4 framer is 1200 bytes in the static Embassy task state, sufficient for
72-channel NAV-SIG. The UART RX ring is 2048 bytes. Replies are decoded in
place without heap allocation or per-satellite stack arrays. The existing
96 KiB SRAM1 linker limit and 32 KiB SRAM2 stack are retained.

MON-RF antenna/jamming codes can be unknown or unavailable; a zero jamming
code does not prove a clean RF environment. SPAN/PGA values are comparative.
Field definitions and keys follow the
[u-blox M10 SPG 5.10 interface manual](https://content.u-blox.com/sites/default/files/u-blox-M10-SPG-5.10_InterfaceDescription_UBX-21035062.pdf).

From the repository root, build both images, program L4 and monitor until Ctrl+C:

```powershell
rtk proxy powershell -ExecutionPolicy Bypass -File scripts/firmware.ps1 aardwolf -Board l4 -Offline -MonitorSeconds 0
```

Host output is captured under `.probe-rs-logs/`. On-card diagnostics are in
`/syslog.txt`. No extra feature flag or `config.caracal` setting is required.
Host tests/build checks do not validate RF behavior or physical standby/wake.

## GNSS recovery after first calibration

Both boards retain calibrated holdover and continue recording through GNSS errors.
On U5, eight UART/checksum/overflow errors, 30 seconds without valid UART while tracking,
or activity after standby settling request recovery, with at least 30 seconds
between attempts. Recovery drives GPS_EN low for 500 ms, drains UART, enables
the receiver and retries. L4 uses PB4 and reruns baud/profile detection; U5
retains its fixed 9600-baud profile. Pending parser and UTC/PPS pairing state
is discarded. PPS alone never supplies UTC. Failed recovery retries non-fatally.
L4 scheduled off periods hold GPS_EN low and disable recovery until wake.
U5 retains its existing software standby behavior.

Warnings and non-storage fault latches attempt syslog logging. L4 attempts a
final drain for asynchronous non-storage latches. Panics retain a checksummed
RAM breadcrumb for syslog replay after reset, cleared after checkpoint. This
is best effort: SD faults prevent writes and power loss loses retained RAM.
Initial calibration/profile admission is still required. Validate on hardware
with bad/missing UART after calibration, continuing PPS, GPS_EN timing,
reacquisition, uninterrupted recording and panic replay after reset.

## L4 GPS sleep policy

The compile-time `GPS_SLEEP_MODE` selects `HW` (default) or `CYCLIC`
(`gps-cyclic` Cargo feature). CYCLIC requests PSMCT after a valid position fix
at 0.1 Hz navigation after 1 Hz acquisition, keeping GPS_EN high, UART connected
and PPS configured at 1 Hz.
See [build instructions and bench validation](../../docs/gnss-cyclic.md).

### HW mode

L4 drives GPS_EN low for receiver shutdown and high for wake; it sends no UART
shutdown command. Wake acquisition allows 300 seconds (initial acquisition
remains 900 seconds). Every wake repeats the full initial baud scan, receiver
identification, transport/PPS setup and readback, bounded diagnostics, and fixed
18-second leap aiding after fresh valid GPS time.
No receiver RTC or RAM retention is assumed. Host calibration and recording
continue in holdover. See [GPS timing policy](../../docs/gnss-gps-time-20261211.md).

L4 quick-cycle update: normal sleep is now five minutes. UART error bursts
remain logged but cannot trigger hardware recovery. Every hardware wake waits
three seconds before discovery, then sends CFG-RST mode 0x02 with navBbrMask=0
after transport verification, waits one second, and restores timing. Raw PPS
output remains enabled before GPS time is valid. UTC anchor admission still
requires valid GPS week/ToW and consecutive matching epochs.

L4 sleep disconnects PA2/PA3 from USART2 and sets both pins to analog/no-pull
before lowering GPS_EN. On wake, GPIOs stay high impedance until the power-on
delay expires; USART2 settings and AF7 pins are restored before discovery.
Initial boot waits at least 50 ms after raising GPS_EN before UART setup.
