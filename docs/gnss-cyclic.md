# L4 GPS sleep policy

The compile-time `GPS_SLEEP_MODE` in `apps/aardwolf/boards/l4/config.rs`
selects `HW` (default) or `CYCLIC` (`gps-cyclic` Cargo feature).

Build CYCLIC without flashing:

```powershell
rtk proxy python scripts/build_aardwolf.py --board l4 --l4-features gps-cyclic --offline
```

Omit `--l4-features gps-cyclic` for HW. With `scripts/firmware.ps1`, select
`-Board l4 -L4Features gps-cyclic`. This is a firmware build option;
`/config.caracal` and RPC do not select it. U5 retains its existing sleep policy.

CYCLIC starts acquisition at full power with a 1000 ms measurement period and
one measurement per navigation solution (1 Hz). After the first valid 2D/3D
position fix, it requests receiver-managed cyclic tracking (PSMCT) and changes
the measurement/navigation period to 10,000 ms (0.1 Hz), keeping
GPS_EN high, UART connected and the existing independent 1 Hz PPS profile
enabled. Position validity does not require native UTC resolution or oscillator
calibration. Time-only acquisition does not trigger PSMCT. Hardware duty cycling
is disabled during acquisition and after calibration; explicit Stop and fault
recovery retain their power controls. Recovery starts again at full power and
waits for a fresh position fix before requesting PSMCT.

`GPS_CYCLIC_NAV_PERIOD_MS` in the L4 compile configuration selects this period.
M7/M8 use CFG-PM2 v1 (`mode=01`, `updatePeriod=10000 ms`) plus CFG-RXM;
M10 uses CFG-PM-OPERATEMODE=2 and CFG-RATE-MEAS=10000 via RAM-only VALSET.
Both keep one measurement per navigation solution and configure reacquisition
instead of inactive backup after fix loss and disable EXTINT power overrides.
Rate and power readback must agree before `GNSS PSMCT verified` is logged;
unconfirmed requests retry every five seconds. No receiver flash/BBR power
settings are saved. NAV-PVT polling also changes to a ten-second cadence after
the request, avoiding repeated polls of the same navigation epoch. Streamed
NAV-TIMEGPS remains one message per navigation epoch; the existing time pairing
check accepts a ten-second GPS advance only with ten captured PPS edges. It
does not invent UTC anchors for the intervening pulses. PPS configuration stays
at 1 Hz; physical independence from the navigation rate is the bench experiment.

Legacy receiver restrictions still apply: M7 and M8 protocols below 18 require
GPS operation without GLONASS for power save mode. This option retains the
receiver's constellation selection. A rejected power command logs
`GNSS power profile NAK`; unverified entry keeps the host tracking without
scheduled hardware shutdown. Confirm readback and physical PPS/current on the
specific module before deployment.

The command layouts follow the [u-blox M8 receiver description, CFG-PM2 and
CFG-RXM](https://cdn.sparkfun.com/assets/learn_tutorials/8/6/9/u-blox8-M8_ReceiverDescrProtSpec__UBX-13003221__Public.pdf)
and [M10 SPG 5.10 interface description, CFG-PM and
CFG-RATE](https://content.u-blox.com/sites/default/files/u-blox-M10-SPG-5.10_InterfaceDescription_UBX-21035062.pdf).

## Bench validation

- Record `gps_pps` intervals before and after `GNSS PSMCT verified`; check
  continuing approximately 1,000,000 us PPS intervals.
- Check 1000 ms NAV-PVT epochs during acquisition, then 10000 ms epochs after
  `GNSS PSMCT verified ... nav_hz=0.1 pps_hz=1`; monitor GPS_EN/UART through calibration.
- Measure receiver current before and after entry under comparable RF conditions.
- Test time-only acquisition, position loss and receiver recovery. Recovery must
  return to full power and wait for a fresh position fix before reentering PSMCT.
- Compare a HW build to confirm the existing shutdown/wake cycle.

Host tests and firmware builds cannot establish physical PPS continuity or
power savings. Existing time admission and raw PPS logging remain in force;
see [GPS timing policy](gnss-gps-time-20261211.md).
