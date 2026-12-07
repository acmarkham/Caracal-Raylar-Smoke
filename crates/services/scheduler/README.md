# UTC RPC scheduler

`raylar-scheduler-service` implements the scheduler ADR without allocation or
hardware ownership. Configuration supplies a validated `ScheduleView`; the caller
lends the shared RPC registry and live controls to each `Scheduler::poll` and
consumes its `Event` values. Construction reports revision/checksum before GPS
acquisition. Reconstructing the service (normally rebooting) clears hard faults.

## Immutable flash objects

Runtime schedules are immutable views of canonical serialized bytes in flash.
`ScheduleView` contains only a slice (two machine words); it has no slot table,
state array or command arena in RAM. Slot lookup and RPC chain traversal read
the flash bytes directly. Only mutable execution state and the current call's
decoded arguments occupy runtime RAM. The firmware checks/logs the active
object's flash address, length and revision before execution.

Configuration parsing, validation and transaction/recovery reporting may use
temporary startup RAM. After the final SD/flash/default selection, the application
consumes the journal into a `FrozenJournal` retaining the FLASH peripheral. It
exposes shared reads without erase/write methods. The schedule borrows that owner,
so the selected pages cannot be rewritten through the journal while executing.
Updates require another startup transaction. `Report.record` identifies the exact
applied generation, including rollback if a newer commit's final readback fails.

The owned `Schedule` type is a construction/serialization helper for configuration
and tests. Firmware no longer keeps one in a `StaticCell`. No format migration is
required: existing format-1 `SCH1` records remain readable in place.

The LED/beeper bench fixture is also flash resident: `include_bytes!` embeds its
299 canonical bytes in `.rodata`. `scripts/generate_scheduler_fixture.py` produces
that object, and a host test compares it with the normal schedule builder. Both
board test adapters use the immutable object without persisting it over the
user's configuration. `scripts/verify_flash_schedule.py` checks the logged device
pointer against the matching firmware image and canonical fixture bytes.

The common U5 and L4 applications load schedules at startup through the
Configuration Manager. A missing SD file restores flash; a newly committed file
without `schedule` disables scheduling. An explicit disabled definition is
`"schedule": { "enabled": false }`. Invalid input retains the committed snapshot.
Loading or replaying startup settings never invokes a schedule's chains.

See [examples/config.caracal](examples/config.caracal) for a schedule that toggles
recording with the compiled capture format. `version` is the user revision;
`revision` is an equivalent spelling (supply one). `format_version` defaults to 1;
other formats are rejected. State keys are decimal 0..15 or hexadecimal `0x0`..`0xF`.
An optional `checksum_crc32` accepts a JSON integer or `"0xA1B2C3D4"`.

## Execution and device limits

- Hour/day/week/month/year cycles align to UTC; weeks start on Monday. Gregorian
  calendar arithmetic supports years 1..9998. Time follows the Time Service's
  POSIX representation; leap seconds do not add a scheduler-specific interval.
- Months and years are divided into equal elapsed-time slots, independently of
  calendar month/day boundaries. Integer microsecond boundaries round upward.
- There are at most 256 slots and 16 states. Each entry or exit chain contains at
  most eight commands. All chains share a 256-byte compiled-command arena.
  A serialized schedule is at most 512 bytes; the complete configuration must
  also fit the existing 976-byte journal payload. Input JSON is bounded to 4096 bytes.
- Expressions use registered command names and scalar literals, with up to eight
  arguments. Integers are decoded against the declared RPC type and range; enum
  names use service-owned variant metadata, for example `recording.set_format("flac")`.
  Parsing validates available service-owned parameter constraints without
  invoking handlers. Arbitrary expressions, nested calls and trailing code fail.
- In production, GPS NMEA/PPS time must have been accepted before the first scheduled command.
  Laboratory time cannot satisfy that gate. The existing Time Service permits
  synchronized and degraded holdover mappings; `Invalid` suspends transitions.
  The adapter polls clock validity/corrections at least once a second and waits
  on absolute UTC slot boundaries. It checks/logs command-chain overruns.
- State entry/exit is sequential; identical states across slots or cycles cause
  no RPC calls. Time corrections jump directly to the selected state. Suspension
  preserves the current state, and resumption changes it only when necessary.
- RPC classifies unavailable/unsupported requests as soft faults by default;
  handler failures, malformed calls and invalid results are hard faults. Commands
  may provide a service-owned classifier. Soft faults continue the chain; hard
  faults latch the scheduler off without rollback or automatic retries.
- Aardwolf on both targets queues live rate/channel/enable changes for its capture
  owner. The owner completes current SD operations, closes files, stops DMA,
  resets the source timeline and rebuilds readers/codecs before restarting the
  hardware filters. Every actual rate/channel change starts new files regardless
  of rotation timing. Encoding stays FLAC (MIC1 plus CRCL for multichannel).
  Use an exit `audio.set_enabled(false)` and an entry that sets the new rate and
  channels before `audio.set_enabled(true)`. That off/on edge survives execution
  in one synchronous poll, even with an unchanged format. Disabled requests can
  stage an intermediate over-budget pair; enabling checks the final pair.
  Applying requests is asynchronous and permits a short capture gap. U5 retains
  its storage/energy gating. Scheduled recording starts in the current slot;
  unscheduled recording retains the next-minute policy. See Aardwolf's
  [shared transition-test configuration](../../../docs/scheduler/dynamic-audio/config.caracal).
- L4 startup configuration admits 16 or 32 kHz mono or four-channel FLAC
  (MIC1 FLAC plus three CRCL companion channels for quad). The L4 reads
  `/config.caracal` from the SD root.
  Its final two 2 KiB flash pages hold the same transaction format used on U5.
  The linker reserves those pages. The SD read reuses the recorder's PCM buffer
  before construction, preserving capture and stack allocations.

## Canonical format 1

All integers use little endian. CRC32 is CRC-32/ISO-HDLC (reflected polynomial
`0xEDB88320`, initial value and final XOR `0xFFFFFFFF`). The CRC covers every byte
below except the final CRC field. JSON whitespace, property order, state
definition order and equivalent scalar literal whitespace do not change it.

| Field | Representation |
| --- | --- |
| Format | `u16`, currently 1 |
| Revision | `u32` |
| Enabled | `u8`, 0 or 1 |
| Repeat | `u8`: hourly=0, daily=1, weekly=2, monthly=3, yearly=4 |
| Slot count | `u16` |
| Slot mapping | `ceil(count/2)` bytes; first slot high nibble, unused final low nibble zero |
| State count | `u8` |
| State definitions | Increasing state ID: `u8` ID, entry chain, exit chain |
| Chain | `u8` call count, then calls in execution order |
| Call | Length-prefixed UTF-8 command name, `u8` argument count, typed arguments |
| CRC32 | `u32` |

Strings have a `u8` byte length. Argument tags are unit=0, bool=1, u8=2, u32=3,
i32=4, u64=5, enum=6. Unit has no payload; bool is a byte 0/1; other scalars have
their native fixed width. Enum payload is a length-prefixed type name and `u32`
discriminant. Names, types, values and all bounds are checked again on restore.
Unknown formats/RPC interfaces are rejected; there is no implicit migration.

Configuration appends `SCH1`, a `u16` schedule length and these bytes to its
existing snapshot payload. Existing snapshots without that extension restore
with scheduling disabled. The journal's independent record CRC and final commit
marker continue protecting the entire configuration transaction.

## Validation

Tests cover UTC/calendar boundaries, GPS gating, suspension, corrections, chain
order, hard/soft faults, canonical checksums, storage limits, flash restoration,
replacement/disable, interrupted commits, borrowed flash storage, corruption,
and selection after post-commit readback failure. Run:

```powershell
rtk cargo test -p raylar-scheduler-service -p raylar-config-service -p raylar-rpc-service -p aardwolf --lib --target x86_64-pc-windows-msvc --offline
```

Device qualification should exercise SD/flash boots on both boards, live enable
changes, GPS acquisition/holdover, and syslog fault/transition records.

For a real SD configuration with laboratory time, build with
`scheduler-sd-test`. This preserves the normal SD/flash selection and persistence
path. It is mutually exclusive with `scheduler-test-clock`, which uses the
compiled output fixture. See the [U5 SD test report](../../../docs/scheduler/SD-CONFIG-20261202.md)
and [input configuration](../../../docs/scheduler/sd-config.caracal).

The [L4 fix and device verification](../../../docs/scheduler/L4-FIX-20261203.md)
records successful SD loading, flash execution and reboot checks after bounding
configuration startup stack use. The explicitly authorized
`bench-sd-detect-bypass` L4 feature skips the faulty card-detect input for bench
testing only. It is independent of clock selection: omit `scheduler-sd-test`
for real GPS/PPS, or select it explicitly for laboratory time. Keep the card
inserted when using that feature; standard builds retain removal detection.
