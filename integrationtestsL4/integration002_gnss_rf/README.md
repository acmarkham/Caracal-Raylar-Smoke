# L4 GNSS RF interference experiment

Standalone STM32L476RG / Caracal Evo application. It depends on the reusable
board/driver/codec crates, with **no dependency on or source changes to Aardwolf**.
Only the workspace member list and lockfile are extended. Build it separately
from U5 targets, using the explicit target below.

## LOW-speed frequency sweep

Build with `--features audio-low-frequency-sweep` for the twelve-point frequency
experiment. MCU SYSCLK stays at **80 MHz**, and PC2 stays at **GPIO_SPEED_FREQ_LOW**
for every profile. No PLL or GPIO slew changes occur between points. Each target
uses the nearest achievable integer SYSCLK divider:

| Requested MHz | Actual MHz (rounded) | Divider | Microphone mode |
| --- | --- | --- | --- |
| 0.4 | 0.400000 | 200 | Low power |
| 0.8 | 0.800000 | 100 | Low power |
| 1.2 | 1.194030 | 67 | Standard |
| 1.6 | 1.600000 | 50 | Standard |
| 2.0 | 2.000000 | 40 | Standard |
| 2.4 | 2.424242 | 33 | Standard |
| 2.8 | 2.758621 | 29 | Standard |
| 3.2 | 3.200000 | 25 | Standard |
| 80 / 24 | 3.333333 | 24 | Outside specified bands |
| 3.6 | 3.636364 | 22 | Outside specified bands |
| 4.2 | 4.210526 | 19 | High performance; duty outside spec |
| 4.8 | 4.705882 | 17 | High performance; duty outside spec |

**80 MHz / 24 has exactly 50% generated duty cycle.** Even dividers give 50%;
odd dividers split the period between floor(divider/2) and ceil(divider/2)
system clocks. The report lists both duty percentages. Dividers 19 and 17
give approximately 47.37–52.63% and 47.06–52.94%, outside the ICS-41350's
48–52% high-performance timing specification. Those points are still run as
RF experiments, with flags in the log/report. The 3.333333 and 3.636364 MHz
points lie between the microphone's 3.3 MHz standard-mode ceiling and 4.1 MHz
high-performance minimum, so audio/modulator behaviour is unspecified there.
These limits come from the [ICS-41350 specification, pages 5–6](https://invensense.tdk.com/wp-content/uploads/2016/02/DS-000047-ICS-41350-v1.1.pdf).

Every frequency has four **20-second** phases: quiet, clock + microphones,
capture without codecs, then capture + codecs with output discarded. There
are no SD reads/writes in these phases. One round takes about **16 minutes**;
the next round reverses frequency order. Capture for **40 minutes** to obtain
two complete rounds after the default 60-second warmup. An SD card is required
for common startup preparation.

DFSDM Sinc4 FOSR/IOSR and hardware scaling generate the closest safe PCM cadence
to 16 kHz directly (within 0.5% for all twelve points). Higher clocks sometimes
need IOSR above 1 to keep the filter gain within its signed accumulator range.
There is no software decimation, resampling or audio high-pass filter. The
codecs retain a nominal 16 kHz workload setting; their output is discarded and
is not a calibrated audio recording. The log/report distinguish actual PCM
cadence from nominal codec rate. Do not combine this feature with `audio-32k`.

```powershell
rtk cargo build -p integration-test-l4-002-gnss-rf --target thumbv7em-none-eabihf --release --features audio-low-frequency-sweep --locked --offline --config integrationtestsL4/integration002_gnss_rf/defmt.toml
rtk proxy probe-rs run --chip STM32L476RGTx --probe 0483:3748 --speed 100 --verify --preverify --non-interactive --no-location --target-output-file l4-rf-low-frequency-sweep.txt target/thumbv7em-none-eabihf/release/integration-test-l4-002-gnss-rf
rtk python scripts/gnss_rf_report.py l4-rf-low-frequency-sweep.txt --output l4-rf-low-frequency-sweep.html
```

The offline HTML adds a frequency-response plot and clock-plan table with target,
actual frequency, error in ppm, divider, duty cycle, microphone mode, FOSR/IOSR
and actual PCM rate. Exact numerator/denominator pairs are logged, including the
explicit 80 MHz / 24 target. JSON/CSV retain these derived values. The matched
satellite C/N0 response compares each satellite's settled median with its own
quiet-state median in the same trial, then takes the median difference. Reference
satellites absent or at zero in the active state are counted separately; their
loss is not converted into a fabricated numeric C/N0 change. No SAT data leaves
the response blank. Spectra and timelines remain selectable by clock profile.

Frequency-dependent loss can identify coupling patterns, but cannot by itself
quantify radiated versus conducted interference. Microphone power modes, clock
duty and current change across this sweep. Compare clock-only with capture and
codecs, then repeat with decoupling/shielding changes under the same setup. Use
the existing slew sweep below if an edge-speed comparison is needed.

## Audio clock and slew sweep

Build with `--features audio-clock-sweep` for the follow-up experiment. The
original five-workload test remains available by omitting that feature.
All sweep cases hold the CPU at 80 MHz and hardware PCM output at **16 kHz**:

| PDM clock on PC2 | SYSCLK divider | Sinc4 FOSR / IOSR | Hardware right shift | GPIO edge settings |
| --- | --- | --- | --- | --- |
| 3.2 MHz | 25 | 200 / 1 | 8 | VeryHigh, Medium, Low |
| 2.0 MHz | 40 | 125 / 1 | 5 | VeryHigh, Medium, Low |
| 1.6 MHz | 50 | 100 / 1 | 4 | VeryHigh, Medium, Low |

For **each of these nine profiles**, repeat these four phases, 20 seconds each:

1. Quiet control: microphone clock, filters, DMA and codecs stopped.
2. Clock + microphones (mode 6): clock output and all eight fitted microphones
   operate; DFSDM input channels, filters, audio DMA and codecs stay stopped.
3. Capture without codecs (mode 7): four hardware filters and DMA run, with
   received PCM discarded in the capture task.
4. Capture + codecs (mode 3): the same filters/DMA and MIC1 FLAC + CRCL encoding
   run; encoded output is discarded.

SDCLK stays gated and there are **no SD reads or writes during sweep phases**.
The SD card is still required for the common startup setup. The GPS receiver,
RF polling, sample rate and channel count stay unchanged across profiles.
Clock-only includes microphone ADC/modulator activity and PDM DATA switching:
it separates these from MCU capture/encoding, not from one another.

A round takes about **12 minutes**. The next round reverses profile order, and
each profile has its own preceding quiet baseline, reducing time/order bias.
Capture for **30 minutes** to obtain at least two rounds after startup/warmup.
`RF_STATE_SECONDS` and `RF_WARMUP_SECONDS` still apply. Do not combine this sweep
with `audio-32k`: 2 MHz cannot produce exact 32 kHz through integer hardware
decimation. No software resampling or high-pass filter is used.

```powershell
rtk cargo build -p integration-test-l4-002-gnss-rf --target thumbv7em-none-eabihf --release --features audio-clock-sweep --locked --offline --config integrationtestsL4/integration002_gnss_rf/defmt.toml
rtk proxy probe-rs run --chip STM32L476RGTx --probe 0483:3748 --speed 100 --verify --preverify --non-interactive --no-location --target-output-file l4-rf-clock-sweep-low.txt target/thumbv7em-none-eabihf/release/integration-test-l4-002-gnss-rf
rtk python scripts/gnss_rf_report.py l4-rf-clock-sweep-low.txt --output l4-rf-clock-sweep-low.html
```

The report adds a **clock profile selector**, a comparison table across profiles,
and microphone-clock harmonic/GPS L1 markers. Changes remain paired with the
quiet state in the same trial. Spectra from different frequencies or GPIO speeds
are not averaged together. JSON/CSV include profile, frequency, slew, divider,
FOSR, hardware shift and round. `trial` records describe the requested settings;
`mic` records include applied DFSDM/GPIO register values with hardware readback
assertions. Existing five-workload logs remain readable:

`Low` uses Embassy `Speed::Low`, the same PC2 OSPEEDR value (00) as STM32 HAL
`GPIO_SPEED_FREQ_LOW`. Existing profile IDs 0–5 are preserved; LOW cases 6–8
are appended at 3.2, 2.0 and 1.6 MHz respectively. Check the loaded clock
waveform against the microphone timing limits before production use.

```powershell
rtk python scripts/gnss_rf_report.py l4-rf-baseline.txt l4-rf-clock-sweep-low.txt --label original --label clock-sweep-low --output l4-rf-clock-comparison.html
```

Channel startup follows the RM0351 synchronization sequence before filters
and DMA start: enable input channels, clear/poll the active clock-absence flags
in **FLT0ISR/FLT0ICR**, then arm clock-absence detection. The check is bounded
to 2 ms. Disabled channels' clock flags are expected to stay set. `RFTEST sync`
records show initial/final status, retries and elapsed time. This corrects the
startup race that could panic at the first 1.6 MHz capture block. Runtime clock
loss remains fatal for all four active channels; overruns remain fatal per
filter. Faults log decoded flags, raw registers and DMA counters. The
`experiment` record identifies this sequence as `dfsdm_startup=channel_sync_v2`.

Hardware verification on 2026-12-15 completed all nine profiles / 36 states
using shortened 10-second states and zero warmup. All 18 channel synchronization
checks passed (one or two attempts), with zero UART, framing, audio or queue
errors and no SD activity inside states. All three LOW profiles read back PC2
OSPEEDR=00. The local trace/report are under `target/gnss-rf-startup-check/`.
The normal build commands above retain 20-second states and 60-second warmup.

### Why a MHz audio clock can affect GHz GPS reception

PC2 is **DFSDM1_CKOUT**, rather than the MCU's MCO pin. The original 3.2 MHz
setting is 80 MHz / 25, with GPIO speed VeryHigh. This was an exact-rate audio
bring-up setting, not a choice validated for GNSS electromagnetic compatibility.
All three sweep clocks are within the ICS-41350 standard-mode range of
1.0–3.3 MHz, so microphone operating mode does not change. Hardware shifts
preserve a safe signed-24-bit output bound; these are RF experiments, not
acoustic gain/filter-response calibration. Medium/Low change the MCU clock pad's
edge drive, not the logic voltage or the microphone DATA output drivers. Verify
clock rise/fall time and signal integrity on an oscilloscope before adopting it
for production; the microphone specifies a 25 ns maximum clock rise/fall time.
See the [ICS-41350 specification](https://invensense.tdk.com/wp-content/uploads/2016/02/DS-000047-ICS-41350-v1.1.pdf)
and [STM32 RM0351](https://www.st.com/resource/en/reference_manual/dm00083560.pdf).

Fast clock/data edges have RF harmonics, and microphone switching currents can
also couple through power/ground. Nearby interference can drive the GNSS gain
control down and reduce sensitivity even if there is no tone exactly at GPS L1.
This mechanism is described in [u-blox's GNSS antenna application note, section 6](https://content.u-blox.com/sites/default/files/products/documents/GNSS-Antennas_AppNote_%28UBX-15030289%29.pdf).
Lower PDM frequency is not guaranteed to be quieter: it changes the harmonic
locations as well as switching activity. The 3.2 MHz clock has odd harmonics at
1564.8, 1571.2 and 1577.6 MHz (orders 489, 491, 493), near GPS L1 at 1575.42 MHz.
The saved baseline's audio-on peaks near 1564.75, 1571.125 and 1577.625 MHz align
with that comb within its 125 kHz spectrum resolution. This supports, but does
not uniquely prove, clock coupling: moving peaks with frequency and reducing
them with slew are the useful next tests. The sweep adapter is local to this
application; the production board driver and Aardwolf clock policy are unchanged.

## Original workload matrix

The receiver stays powered and configured for continuous, 1 Hz navigation.
After receiver discovery, SD setup and a **60 second quiet warmup**, these modes
repeat indefinitely in order, for **20 seconds each**:

| Mode | CPU | Microphone capture and codecs | SD writes |
| --- | --- | --- | --- |
| 1 | Sleeping between diagnostic events | Off | None |
| 2 | Continuous integer mixing in ~2 ms cooperative slices | Off | None |
| 3 | Capture and encoder work | Four channels, discard encoded output | None |
| 4 | Normal async operation | Off | Dummy data, target 128 KiB/s |
| 5 | Capture, encoder and filesystem work | Four channels, save MIC1 FLAC + CRCL companions | Real encoded audio |

Clock frequencies stay fixed: system 80 MHz, PDM 3.2 MHz, SD kernel 48 MHz and
SD bus 24 MHz when enabled. CPU low load means idle/WFE, not a lower MCU frequency.
The card stays powered and initialized. SDCLK is gated in modes 1–3 and warmup;
these modes issue no SD reads/writes. This includes SD bus clock interference in
the SD-active comparison. The shared L4 SD driver normally leaves SDCLK running:
build with `--features sd-clock-always-on` to hold it on throughout all modes and
compare idle-clock coupling with write activity. The policy is stamped in the
boot record, and every clock gate change is logged. Neither policy measures
removing power from the card; no SD divider or MCU frequency changes mid-run.
DFSDM conversions, PDM clock output and the DFSDM peripheral clock are stopped
outside audio modes. No LED blinking, radio or USB workload is added.

Audio uses the production L4 hardware DFSDM profile at 16 kHz, all four rising
edge lanes (PB12, PC7, PB6, PB10), MIC1 FLAC fixed predictor 1 / 32-bit container /
256-frame blocks, and CRCL v2 / 10 bits / minimum shift 6 / 256-frame blocks.
These match Aardwolf's compact L4 codec parameters. Mode 3 runs those same codecs
and discards their output, isolating storage when compared with mode 5. There
is no software decimator, high-pass filter or DC blocker. Capture uses an
interrupt executor and a 96 ms PCM queue at 16 kHz (48 ms at 32 kHz).
Audio loss/overrun stops the experiment visibly; it is never filled with silence.

This is a controlled recording workload using real captured audio and the shared
codecs/filesystem, not the full Aardwolf scheduler, configuration, journaling,
minute rollover, sensors or syslog chain. Its smaller write aggregation also
means its exact write timing differs from Aardwolf. Use the measured SD-block,
byte and latency counters when comparing workloads.

## Build and record RTT

From the repository root, in PowerShell:

```powershell
rtk cargo build -p integration-test-l4-002-gnss-rf --target thumbv7em-none-eabihf --release --locked --offline --config integrationtestsL4/integration002_gnss_rf/defmt.toml
rtk proxy probe-rs run --chip STM32L476RGTx --probe 0483:3748 --speed 100 --verify --preverify --non-interactive --no-location --target-output-file l4-rf-baseline.txt target/thumbv7em-none-eabihf/release/integration-test-l4-002-gnss-rf
```

The second command flashes, resets and monitors RTT, saving **decoded** target
output directly to the named log. Stop with Ctrl+C after several complete cycles
(e.g. 10–15 minutes). Use the appropriate probe selector if this is not your
ST-Link. Add `--connect-under-reset` if needed for attachment. `rtk proxy` keeps
every logger line intact. The report tolerates probe-rs timestamps/colour and
UTF-8/UTF-16 text logs; do not feed it binary RTT capture data.

RTT is deliberately nonblocking, with an 8 KiB buffer, so a slow/disconnected
monitor cannot halt the MCU inside a logging critical section. Keep monitoring
attached from reset. The report flags missing spectrum chunks, sparse data,
health gaps and UART/audio errors. Probe traffic can itself couple into RF:
keep probe connection, SWD speed and log settings identical between trials.

Use an exFAT card with at least `4 MiB + state_seconds × sample_rate × 12 + 2 MiB`
free. Every boot creates a new `/rf-test-NNNN/` directory. Only files in that
new directory are written: a 4 MiB circular dummy-write file and `mic1.flac` /
`array.crcl`. The audio pair is replaced on each mode-5 visit, so storage remains
bounded within a boot. Close/flush work occurs at mode boundaries, and recording
ends on a codec block boundary; actual durations are logged. Startup settings
at `/config.caracal` are not read or changed. No config file is required.
Audio has no GNSS-calibrated timestamps. CRCL uses laboratory epoch zero,
status Degraded and unbounded UTC uncertainty, as its format requires an anchor.
Remove power after the relevant `RFTEST end` record in an idle mode
if preserving the final audio files matters.

## Report and compare decoupling changes

```powershell
rtk python scripts/gnss_rf_report.py l4-rf-baseline.txt --output l4-rf-baseline.html
rtk python scripts/gnss_rf_report.py l4-rf-baseline.txt l4-rf-decoupled.txt --label baseline --label added-capacitors --output l4-rf-comparison.html
```

Open the HTML locally. It needs no Python packages, server or internet connection.
Select a run/boot session and RF block. It includes state-coloured timelines,
I/Q/noise/CW/AGC/PGA views, spectrum overlays and a heatmap, state medians, changes
from quiet mode in the **same cycle**, sample counts and workload evidence.
Adjacent `.json` (all parsed records and complete spectra) and `.csv` (state/block
summaries) files support further analysis. Missing/unsupported properties stay
missing. A reset starts a separate session, so timestamps/cycles cannot collide.

The default summary excludes the first 3 seconds and final 1 second of each
completed state (`--settle-seconds`, `--tail-seconds` override this). Timelines
retain transition samples, warmup and incomplete states. Timestamps are MCU
monotonic **receive times**, not exact RF measurement epochs. Receiver filtering,
AGC and acquisition have memory; collect several cycles, watch the quiet period
after mode 5, and use longer states/warmup if reacquisition is slow. Missing
navigation updates are not interpreted as either a valid fix or a lost fix.

Keep antenna position, sky view, board orientation, SD card, power source,
probe and surrounding electronics fixed between capacitor/shielding trials.
No-fix reception still supplies useful RF diagnostics; the test does not wait
for a fix before cycling. Increase warmup for a first acquisition study.

## M10 and M8 diagnostics

USART2 TX PA2 / RX PA3 uses a 4096-byte **interrupt-buffered** receiver, preserving
DMA1 channels 4–7 for four-channel DFSDM. PB4 stays high (GPS enable), and PB5 PPS
edges are logged without LED activity. Baud discovery polls MON-VER at 38400,
9600, 115200, 57600, 19200, 230400 and 4800. Baud and constellation selection are
preserved. Only M8/M10 receivers are accepted.

Startup sets continuous power, 1000 ms measurement rate, navigation rate 1 and
UBX-only UART output in volatile RAM. M10 uses VALSET followed by RAM VALGET;
M8 uses legacy commands with power/rate readback. Configuration rejection or
missing required readback stops the run. No receiver reset/save/BBR/flash command
is issued. These RAM settings remain until receiver restart or reconfiguration.
M8 enables ITFM by read-modify-write, preserving thresholds and antenna settings.
M10 requests ITFM separately: firmware that rejects it still supplies noise,
CW and I/Q, with jamming state 0 meaning unknown/disabled. Its ACK/NAK is logged.

| Property | M10 | M8 | Logged units |
| --- | --- | --- | --- |
| Noise, AGC, CW and antenna state | MON-RF, every second | MON-HW, every second | Receiver noise units, AGC counts, CW 0–255 |
| I/Q offsets and magnitudes | MON-RF | MON-HW2, every second | Signed I/Q offsets, unsigned magnitudes |
| PGA, full 256-bin coarse spectrum per RF path | MON-SPAN, every second | Probed every 30 seconds; usually unavailable | PGA dB; all spectrum bytes preserved |
| Navigation/fix/SV count/accuracy/DOP | NAV-PVT every second | Same | Raw flags, ms TOW, mm accuracy, centi-DOP |
| Each satellite's C/N0, elevation, azimuth, residual and flags | NAV-SAT every five seconds | Same | dB-Hz, degrees, decimetres, raw flags |
| PPS | Every rising edge | Same | MCU microseconds, interval and sequence |

Polls are staggered in 200 ms slots. Capability records distinguish successful
replies, NAK and timeout. A timeout is **not** proof a feature is unsupported;
low baud, receiver congestion and UART loss can also cause it. M8 NAK of SPAN
is normal. Keep the baud fixed between trials; 38400 or above gives more
headroom. A large pre-existing stream of periodic UBX messages can consume UART
bandwidth and will be visible in diagnostic gaps/health counters.

Every structured record begins `RFTEST <kind>`, followed by space-separated
`key=value` fields. Measurement records carry `ms`, `cycle`, `mode` and UBX
`seq`; mode 0 is startup/transition. `span` carries metadata, and four `bins`
records carry offsets 0/64/128/192 and 128 hex characters each. Join by boot,
`seq`, `block`; all four are required for a valid spectrum. Unknown UBX replies
are retained as `raw` payload chunks. `state`, `end`, `health`, `cpu`, `dummy`,
`codec`, `capability`, `ack` and `fault` records supply experiment provenance.

Spectrum is comparative, **not calibrated input power**. The report defaults
to 0.25 dB/LSB and center bin 127, following
[M10 SPG 5.10 R03](https://content.u-blox.com/sites/default/files/u-blox-M10-SPG-5.10_InterfaceDescription_UBX-21035062.pdf).
Older SPG 5.00 documentation uses bin 128 and documents amplitude differently;
the report exposes scale/bin-center controls and JSON retains raw values.
PGA is separate from the bins. The optional “subtract PGA” view is an approximate
gain comparison; fixed internal/external LNA gains are excluded. I/Q here means
receiver imbalance/magnitude statistics, not raw baseband sample capture.
M8 layouts follow [UBX-13003221](https://content.u-blox.com/sites/default/files/products/documents/u-blox8-M8_ReceiverDescrProtSpec_UBX-13003221.pdf).

## Adjust the experiment and run host checks

Build-time settings (PowerShell environment, then repeat the build command):

```powershell
$env:RF_STATE_SECONDS = '20'    # 10..600
$env:RF_WARMUP_SECONDS = '120'  # 0..3600
$env:RF_DUMMY_KIB_S = '128'     # 2..1024
```

These are validated and stamped in the boot record. Remove the variables to
restore defaults. Add `--features audio-32k` to the build for exact 32 kHz
hardware DFSDM output; this also changes both codec sample rates.

```powershell
rtk cargo test -p integration-test-l4-002-gnss-rf --no-default-features --lib --target x86_64-pc-windows-msvc --locked --offline
rtk python -m unittest discover -s scripts -p test_gnss_rf_report.py
```

Build/protocol/report verification does not establish RF behaviour on the board.
Inspect the first captured run for `profile ... verified=true`, all five states,
successful RF/SPAN/PVT replies and zero UART/audio/queue errors before using the
data to judge decoupling changes.
