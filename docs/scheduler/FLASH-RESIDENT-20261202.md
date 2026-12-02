# Immutable flash-resident schedules — 2026-12-02

Runtime schedule tables and RPC chains now stay in flash. The scheduler holds a
`ScheduleView`: a borrowed slice, two machine words (8 bytes on these MCUs).
Its metadata access, slot lookup and bounded state/command traversal read the
canonical bytes directly. Mutable scheduler state and each RPC call's decoded
arguments still use RAM. Configuration parsing, transaction validation and
rollback reporting may use temporary startup buffers; no complete schedule
object is retained in RAM after startup.

The persistent format remains version 1, including the existing `SCH1` extension
and CRC32. Existing configuration records need no migration. Startup records the
exact journal slot/generation actually applied. After configuration selection,
the application consumes the writable journal into a `FrozenJournal` owning the
FLASH peripheral, with shared read methods and no erase/write API. Runtime views
borrow this owner. Reconfiguration uses a new startup transaction after reset.
This also preserves the old selected schedule if a newer record was committed
but its final readback failed and startup rolled back to the older settings.

The output-test fixture is a 299-byte canonical object embedded in `.rodata`
using `include_bytes!`. Both board adapters use it directly. A host test checks
byte-for-byte equivalence with the configuration schedule builder. Firmware
checks and logs that the runtime view's address is within MCU flash.

## Verification

- 68 host tests passed across scheduler, configuration, RPC and shared app.
- 29 shared-app L4-profile tests passed.
- 26 shared-app synthetic-clock tests passed.
- The compile-fail API test passed, confirming a frozen journal has no persist method.
- U5 and L4 production release builds passed.
- U5 and L4 synthetic-clock release builds passed.
- Tests cover borrowed backing pointers, no retained tables, CRC and format
  rejection, state/slot limits, corrupted/uncommitted records, reboot recovery,
  and exact record selection after a post-commit readback failure.
- The previous U5 test image retained two 568-byte schedule globals. The new
  image replaces those with a 32-byte frozen flash owner; its fixture bytes are
  in `.rodata`. The view and ordinary mutable execution state remain small RAM
  values.

## U5 device check

The new image programmed/verified in 85.14 seconds and booted with synthetic UTC.
SD mounting then failed with:

```text
storage mount failed Filesystem(InvalidFileSystem { reason: "no upcase table found in root dir" })
```

This prevented the normal application from starting the scheduler, so this
image's on-device cycle check remains blocked. No filesystem repair, formatting
or configuration replacement was performed.

A separate readback of **299 bytes at `0x08069E90`** succeeded and matched the
canonical fixture byte-for-byte. ELF section headers place that address inside
`.rodata` (`0x08060510`..`0x0806D02C`), before the flash load image of `.data`.
The L4 image places the same immutable bytes at `0x080433F8`.

Evidence:

- [Device run](evidence/u5-flash-resident-01.log) and [metadata](evidence/u5-flash-resident-01.json).
- [U5 readback comparison](evidence/u5-flash-resident-readback.json).
- [Image address checks](evidence/flash-resident-image-check.json).

The host `FrozenJournal` tests exercise schedules inside simulated mapped
configuration pages. The physical U5 check above verifies the compiled fixture;
activation of an SD-committed schedule from the reserved journal pages still
needs a device run with a mountable card.

Update: the replacement-card run subsequently passed SD provisioning, journal
readback, execution and reboot checks. See [SD configuration test](SD-CONFIG-20261202.md)
for the results and recorded startup beeper soft fault.
