# L4 M8 and M10 recording from GPS time

L4 M8/M10 recording now acquires timing from GPS week and time of week plus
hardware PPS. Position and the receiver's native UTC validity are independent
of recording admission. File names and the existing scheduler still use the
UTC-shaped calendar derived from GPS with the explicit policy
**UTC = GPS minus 18 seconds**. No position is invented. M7 keeps its NMEA
timing path with a recent NAV-PVT tAcc below 10 ms; U5 is unchanged.

## Rationale for the fixed offset

The observed failure was a valid position with unresolved UTC and no useful
UTC-based PPS. A receiver can know GPS time before it has decoded the broadcast
UTC conversion information. Waiting for that information delayed recording by
minutes. The recorder needs GPS second alignment, not a position or a native
UTC solution, to start audio.

This application deliberately adopts a fixed GPS-minus-UTC offset of 18 s.
On 15 October 2026 the 28th CGPM adopted Resolution 5, making continuous UTC
effective on 20 May 2027 and increasing the permitted UT1-minus-UTC magnitude
to 3600 s. This supports treating the existing integer offset as a long-term
engineering policy. The resolution establishes continuity, rather than itself
specifying a GPS offset of 18 s. That numeric value remains explicit firmware
policy and must be reviewed if authoritative time-scale information disagrees.
See the [adopted BIPM resolution](https://www.bipm.org/en/cgpm-2026/resolution-5).

The policy applies immediately to this firmware, including operation before
20 May 2027. It is not a historical leap-second conversion table. Receiver
reports never silently change the applied offset. Both the raw reported offset
and the assumed offset are retained in logs; a valid reported disagreement
produces `WARN gps_utc_offset_mismatch`.

## Receiver configuration and aiding

At initialization and every hardware wake, the volatile configuration selects:

- TIMEPULSE0 on the GPS time grid, rising edge at the integer GPS second;
- one-second period, synchronized to GNSS, with GPS time-grid alignment;
- zero pulse length while unlocked and 100000 microseconds when locked;
- locked-parameter switching enabled, suppressing PPS until GNSS time is valid;
- NAV-TIMEGPS output on UART1 at each navigation epoch.

On L4 M10, `CFG-TP-LEN_TP1=0`, `CFG-TP-LEN_LOCK_TP1=100000`, and
`CFG-TP-USE_LOCKED_TP1=1` select receiver lock gating. L4 M8 uses the equivalent
CFG-TP5 settings. The independent host settling gate remains required: receiver
lock alone does not establish stable captured cadence. Every captured rising edge
is logged, including during baud
discovery, profile initialization and recovery. L4 UTC anchor admission requires
TIMEGPS `valid & 0x07 == 0x07`, the PPS settling window below, verified timing
configuration and consecutive matching GPS/PPS epochs. `03` can supply aiding
but cannot admit time anchors. Acquisition pulses alone never label UTC.
Pulse configuration is verified by profile readback.

M8 uses CFG-TP5 and CFG-MSG; its existing antenna/RF-group and user pulse delays
are read and preserved. M10 uses CFG-VALSET to RAM and CFG-VALGET RAM readback;
its existing delay keys are untouched. Readback must verify the pulse profile
and TIMEGPS output before time anchors can be admitted. Timing configuration is
not written to BBR or receiver flash. The existing UART transport's RAM/BBR
profile remains separate. M10 also enables assistance acknowledgements in RAM.

As soon as NAV-TIMEGPS has valid ToW and GPS week and tAcc below 10 ms, the host supplies
UBX-MGA-GPS-UTC with current and future leap offsets both 18, UTC polynomial
A0/A1 both zero, and reference week/ToW from that GPS observation. The reference
week is encoded modulo 256 and ToW in the protocol's 4096-second units.
Equal current/future offsets introduce no scheduled leap step.

This is an integer-offset approximation, not externally measured subsecond
GPS-to-UTC correction data. No UTC clock, build date or artificial position is
sent as time assistance. A valid week is needed along with ToW to construct an
absolute timestamp and current assistance reference. A ToW-only observation
does not supply that missing date.

Sending is retried at most three times, at least two seconds apart. MGA ACK
acceptance/rejection is logged when supplied by the receiver. M8 configurations
that do not enable assistance ACK can leave acceptance unconfirmed; a successful
UART send is not reported as receiver acceptance. Timing admission uses GPS
directly and therefore does not wait for aiding acceptance or native UTC flags.

Packet definitions follow the
[M8 protocol specification](https://content.u-blox.com/sites/default/files/products/documents/u-blox8-M8_ReceiverDescrProtSpec_UBX-13003221.pdf)
and [M10 SPG 5.10 interface description](https://content.u-blox.com/sites/default/files/u-blox-M10-SPG-5.10_InterfaceDescription_UBX-21035062.pdf).

## GPS and PPS admission

The L4 binary adapter decodes checksum-validated, streamed NAV-TIMEGPS epochs.
It does not poll TIMEGPS for admission: a poll near a pulse can return the
preceding navigation epoch. Native NMEA UTC is excluded from this M8/M10 path
so that it cannot overwrite or duplicate the chosen time policy.

To admit a time label, the adapter requires valid GPS week and ToW, a valid
payload/range, reported GPS time accuracy strictly below 10 ms, and
an epoch within 2 ms of an integer GPS second. Signed fTOW and week-boundary
carry are handled before calendar conversion. The label is paired only to a
real captured PPS at or before receive time, no more than 750 ms old. The
initial candidate needs a subsequent observation with consistent GPS-second
and captured-PPS-count advances. Duplicate epochs, stale edges and inconsistent
advances are rejected; pairing can resume after a consistent subsequent pair.

L4 M8/M10 additionally treats time as untrusted until PPS settles after TIMEGPS
first reaches `07`. The first raw capture after that message is the baseline.
Fifteen consecutive intervals must each be 1000000 ±20 microseconds; the next
clean edge is the first eligible anchor. This is a nominal 15-second window,
with tolerance for the measured L4 oscillator error. Every raw capture is
checked, including pulses between UART messages. An incorrect interval,
extra/missed capture, or sequence discontinuity restarts the window using the
current edge as baseline. Loss of `07` or acceptable GPS accuracy revokes
trust; the next valid observation starts a fresh window. Every hardware wake
or transport reinitialization clears the gate. Qualification continues while
tracking, so a later cadence error also requires a fresh window.

Until qualification, the adapter publishes no time correlation: recording
cannot start from that GPS time, and the Time Service cannot seed oscillator
calibration. Real position reporting and raw PPS logs continue. The epoch/count
pairing check runs during settling so the qualifying edge can be admitted
without another warm-up pair. U5 and the L4 M7 NMEA path are unchanged.

Pulses can exist before GPS synchronization; a blinking LED alone is not time
readiness. GPS validity and actual captured-edge/epoch checks remain required.
Serial pairing cannot independently prove fine phase lock of a free-running
output. Receiver GPS uncertainty is rounded up to microseconds and added to the
existing capture bound in each anchor. Solutions at or above 10 ms, including
the observed 20.02 ms epochs, cannot label PPS or seed the pairing history.
Verify initial phase against a reference PPS.

This retains the serial-latency association contract of the existing NMEA/PPS
path. It requires epoch output to arrive within that window; prolonged UART
backlog remains a transport problem to diagnose, not proof of current time.
The chained timer's capture timestamp and counter pass through to the existing
Time Service estimator. There is no software PPS generated from UART arrival.

Time-only acquisition notifies the existing GPS duty-cycle manager without
publishing a fake location. Actual valid NAV-PVT positions update the Location
Service separately. `num_fixes` continues to count positions; the manager's
historically named `got_first_fix` also means successful time acquisition for
this adapter. Thus `Calibrating` with no position fixes can be expected.

Recording starts at its normal next calendar-minute boundary using GPS-derived
time. Oscillator calibration, holdover and phase qualification remain in the
shared services. Initial acquisition/RF diagnostics continue through frequency
calibration, even after the first accepted anchor. They stop once calibration
is locked and an anchor has been accepted in this tracking window, and restart
on wake. Standby generates no periodic host UART traffic.

## Persistent records for later alignment correction

Every captured rising edge emits a `gps_pps` record with the hardware edge
sequence, monotonic microseconds, 1 MHz capture ticks, interval from the
previous raw edge, IRQ capture age and latest NAV-TIMEGPS validity flags (zero
before the first message and after power-off). Hardware capture timestamps
are retained even if task polling or UART processing is delayed. These records
have no receiver-time or Time Service validity gate and are never throttled.
They go to RTT from startup and to `/syslog.txt` once the SD log is open; keep
RTT attached from reset for the complete initial phase trace. Early pulses
do not occupy the bounded syslog queue before SD readiness.

During initial discovery, PPS is drained concurrently with receiver setup.
The same source retains the interval history when the shared GPS driver starts
and continues draining during recovery. The raw `edge` sequence starts with
hardware capture; the driver's `pps_count` starts after initial discovery.
Join `gps_pps` to `gps_time_join` using `capture_ticks`.

The main L4 application retains `BufferedUart` interrupt reception and its
existing DFSDM DMA assignments. No UART DMA buffering is used in this image.

The first GPS observation, the first successfully joined GPS/PPS observation,
and then observations at approximately 30-second intervals while awake are
written to `/syslog.txt` and RTT:

- `gps_time`: full GPS week, integer ToW milliseconds, signed fTOW nanoseconds,
  validity flags, reported time accuracy, raw receiver leap offset, applied
  offset and `source=fixed`. The raw offset is meaningful only when validity
  bit 2 is set; it may itself reflect the assistance supplied by this firmware.
  `admitted=true` now means the adapter actually published a matched,
  PPS-qualified observation; valid receiver flags alone are insufficient.
- `gps_time_join`: GPS seconds since 1980-01-06, corresponding derived Unix UTC
  seconds, captured PPS sequence/counter and receive monotonic ticks; otherwise
  an explicit unmatched indication.
- Assistance attempt/ACK records and any fixed-versus-receiver disagreement.
- `gps_pps_trust`: `Started`, `Reset`, `LostValidity` and `Qualified` events,
  with `window_s=15 tolerance_us=20`. Capture-driven events retain the raw
  edge number and monotonic timestamp. The first successful time join follows
  qualification, rather than preceding receiver acquisition phase changes.

GPS seconds and the applied offset preserve enough information to change the
integer alignment later, rather than trusting filenames alone. Files retain
the existing boot/firmware/time metadata. While GPS_EN is low the log marks
GPS unavailable and the Time Service continues calibrated holdover; it does
not claim newly measured GPS time while powered off.

L4 also polls UBX-TIM-TP alongside NAV-PVT while awake (normally once per
second, including after calibration). Each checksum-validated, 16-byte reply
emits `gps_tim_tp` with week, ToW, raw fractional milliseconds, signed quantization
error in picoseconds, raw `flags` and `ref`, decoded `next_locked` (inverse of
M10 flag bit 5, TpNotLocked), and `qerr_valid` (inverse of bit 4). TIM-TP describes
the **next** pulse; these diagnostics never label an earlier captured edge or
replace NAV-TIMEGPS admission. No polls are sent during hardware sleep.
Flag definitions follow the [M10 SPG 5.10 interface description, section 3.18.2](https://content.u-blox.com/sites/default/files/u-blox-M10-SPG-5.10_InterfaceDescription_UBX-21035062.pdf).

## L4 receiver power and cold wake

L4 duty cycling drives GPS_EN low to shut down the receiver and high to start
it again. It sends no UART standby/shutdown command. Receiver RTC, RAM, aiding
and UART baud retention are not assumed: the observed wake failures justify
treating each power-on as a fresh receiver start.

Before lowering GPS_EN, PA2/TX and PA3/RX are disconnected from USART2 and
placed in analog mode with no pull resistors. The awake RX pull-down is
therefore removed during sleep. The UART object retains exclusive pin ownership;
the board changes only the GPIO mux, in an interrupt-masked critical section.
After GPS_EN rises, pins remain high impedance through the wake delay and
stale-buffer drain. The UART is reconfigured at 38400 baud and PA2/PA3 AF7 is
restored before discovery. Initial boot also holds both pins high impedance,
raises GPS_EN, and waits at least 50 ms before constructing the UART. Recovery
power cycles use the same pin sequencing. This addresses UART-pin leakage;
it does not isolate other receiver connections or guarantee zero supply current.

Each wake repeats the first-start baud scan, MON-VER receiver identification,
38400-baud transport configuration/readback, GPS-grid PPS and NAV-TIMEGPS
configuration/readback. It resets partial frames, old time/PPS pairing,
configuration acknowledgements and leap-aiding state. Fixed 18-second
MGA-GPS-UTC aiding is therefore sent again when fresh valid GPS time arrives.
Acquisition diagnostics are enabled again with the same bounded rates and
disabled after a new accepted PPS anchor. Long initialization runs outside
the shared driver's short cancellable UART-read deadline.

The wake acquisition budget is 300 seconds (previously 90); initial acquisition
retains its existing 900-second budget. A timeout powers the receiver off and
uses the normal retry schedule. UART polls and automatic hardware recovery
cannot re-enable a receiver during its scheduled off interval. Calibration,
recording and the host Time Service continue through receiver power cycles;
phase qualification still controls shutdown after reacquisition.

L4's maximum on-window for post-acquisition phase tracking is 300 seconds
(previously 180); U5 retains 180 seconds. This deadline is measured from power-on.
The initial ten-minute oscillator calibration still waits for frequency lock.

Normal off time is 1800 seconds on both L4 and U5 for cadence comparisons;
the explicit L4 `bench-gps-cycle` feature remains 30 seconds. U5's wake search
budget is 120 seconds (previously 90) for poor sky view trials; its initial
acquisition budget remains 900 seconds.
UART hardware/checksum/overflow errors remain logged but no longer trigger L4
power-cycle recovery. Silent transport or an explicit recovery request can
still trigger recovery; normal acquisition timeouts use the off/retry schedule.

After GPS_EN rises, wake initialization drains stale UART bytes and waits
three seconds before baud discovery/configuration. Once the transport is
verified it sends UBX-CFG-RST with `navBbrMask=0x0000`, `resetMode=0x02`, and
reserved byte zero: a controlled GNSS-only software reset clearing no BBR
navigation-data sections. It waits one second, clears partial frames, and
restores/verifies the timing profile. This requests preservation of any data
that survived hardware power-off; it cannot restore data already lost.

Logs include `GNSS power=off GPS_EN=low`, `GNSS power=on GPS_EN=high
cold_start=true acquisition_s=300`, repeated detection/profile/aiding records,
and `gps_power_off_verified` when UART and PPS counters remain quiet. These
are functional checks; GPS_EN electrical behavior and cold acquisition still
need verification on the attached board.

Records remain below the existing 192-byte message limit. GPS telemetry adds
normally two records per 30 seconds; it remains active after RF acquisition
diagnostics stop. The 2048-byte UART RX ring is restored. L4 has two subscriber
slots per GPS stream and one retained event per raw diagnostic stream, matching
its actual watcher usage and fitting the additional timing state in SRAM1.
The PPS qualification state reserves 48 bytes from L4's previous 3072-byte
heap allowance; SD/audio buffers and the SRAM2 stack retain their sizes.

## Build and program

From the repository root, build both release images and program/monitor L4:

```powershell
rtk proxy powershell -ExecutionPolicy Bypass -File scripts/firmware.ps1 aardwolf -Board l4 -Offline -MonitorSeconds 0
```

If the current images are already built, program and monitor them with:

```powershell
rtk proxy powershell -ExecutionPolicy Bypass -File scripts/firmware.ps1 aardwolf -Board l4 -NoBuild -MonitorSeconds 0
```

Ctrl+C ends monitoring. Host output is captured under `.probe-rs-logs/`.
No `config.caracal` change or additional feature flag is required.

## Verification

17 December PPS qualification validation: 74 L4-profile and 40 shared host
application tests pass. Regressions exercise both recorded acquisition phase
transitions, the full 15-interval window plus next-edge admission, tolerance
boundaries, inter-message extra pulses, missed captures and validity loss.
They pass the qualifying observation through the actual GPS publication and
Time Service anchor converter and verify that no earlier acquisition event
or calibration sample is produced.

Host regressions cover GPS-valid/UTC-unresolved input without any position,
negative fractions and week/midnight carry, assistance fields, strict M8/M10
configuration readback, delayed/duplicate PPS matching and recovery from a
count mismatch. A time-only publication is passed through the real Time Service
anchor converter, checking both its UTC label and captured edge timestamp while
the location remains absent. Release builds check both board compositions and
the L4 linker memory/stack limits.

Physical M8/M10 testing must confirm raw PPS before GPS validity and the phase
transition at acquisition, MGA acceptance on the attached firmware, time-only audio start,
and repeated hardware power-off/cold wake with uninterrupted recording and GPS log joins.

Host validation on 11 December: 64 L4-profile application tests, 40 shared
application tests and 21 GPS driver tests pass; U5/L4 release builds pass. Cold
wake initialization is tested before calibration with configuration taking
longer than the cancellable UART-read deadline, once per power-on and never
while powered off. The
broader Time Service suite has four failures in existing estimator tests
(`estimates_frequency_error_with_long_baseline_regression`,
`frequency_regression_rejects_one_in_window_outlier`,
`hardware_scale_sample_handles_small_capture_quantization`, and
`holdover_warning_is_one_way_until_an_anchor_is_accepted`). The same four fail
with the L4 profile disabled; the estimator source is unchanged. The new
GPS-only test separately checks conversion and ingestion of a real PPS anchor
into that estimator. The broader suite is therefore not claimed to pass.
