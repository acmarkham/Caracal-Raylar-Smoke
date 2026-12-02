# Startup configuration

`raylar-config-service` is a `no_std`, heapless resolver and transaction manager.
Services opt their RPC setters into configuration with service-owned metadata. The
application supplies complete compiled defaults, a non-mutating whole-snapshot
validator, the normal RPC context and a two-slot `FlashStorage` implementation.

On U5 place `config.caracal` at the SD root, for example:

```json
{
  "schema_version": 1,
  "audio": { "enabled": true, "sampling_rate_hz": 48000, "channel_count": 1 },
  "recording": { "format": "flac" }
}
```

Missing properties come from the current firmware defaults. A valid SD candidate
replaces flash as a complete snapshot. Missing/rejected SD input restores flash,
then defaults. Setters never persist independently. Inspect `Report` for the
source, rejected-input errors and committed/unchanged generation.

U5 currently admits mono at 2/4/8/16/32/48/96 kHz, four channels at
2/4/8/16 kHz, and six channels at 8/16 kHz. Both WAV and FLAC are available;
array mode retains the existing CRCL plus MIC1-reference policy. A low-rate
partial file must explicitly select an admitted channel count rather than
inheriting six channels from the compiled defaults.

The U5 adapter uses the final two 8 KiB flash pages. All U5 builds must retain
`config-u5.x` (included by workspace Cargo configuration). Ordinary flashing
preserves these pages; mass erase does not. No migration or runtime reload exists.

Schedules use the optional `schedule` root property, are validated without
invocation, and commit with the same complete snapshot. See the
[scheduler format and limits](../scheduler/README.md) and its example configuration.
After startup selection, the firmware consumes the writable journal into an
immutable `FrozenJournal` and executes a borrowed `ScheduleView` directly from
the chosen record's memory-mapped flash bytes. No complete runtime schedule is
retained in RAM. Configuration reports retain the exact selected record location
so a failed update cannot accidentally activate a newer, unapplied record.
The common L4 app now uses the final two 2 KiB flash pages and reserves them in
its linker script. Its capture configuration is fixed to 16 kHz/four-channel/FLAC;
`audio.enabled` and scheduled enable/disable operations are supported.

Run host tests:

```powershell
rtk cargo test -p raylar-config-service -p aardwolf-common --lib --target x86_64-pc-windows-msvc --offline
```

Run the two-boot SD/flash test on an attached U595:

```powershell
rtk proxy powershell -ExecutionPolicy Bypass -File scripts/test_config.ps1
```

The target test writes unique `cfgtest-*` files and temporarily commits fixtures.
It saves/restores the original effective snapshot and leaves `/config.caracal`
untouched. If interrupted before restoration, retain its backup file and rerun
the **same test binary** to complete restoration before starting a new test ID.
