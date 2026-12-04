# Caracal configuration and schedule builder

Open [index.html](index.html) in a modern browser. It works directly from disk,
without a server, installation, network access, or third-party dependencies.
Keep `index.html`, `styles.css`, `core.js`, and `app.js` together.

1. Choose **L4 / Caracal Evo** (circle) or **U5 / Caracal Raylar** (octagon).
2. Select channels, rate, encoding, and whether recording starts enabled.
3. Optionally enable a UTC schedule. Choose a state, then click/drag slots or
   paint an inclusive range. Space/Enter paints the focused slot. Presets provide
   06:00–18:00 daily recording or five minutes per hour.
4. Add states and populate their ordered entry/exit RPC chains with dropdowns.
   Set LED indices, on/off values, or beep frequency/duration as appropriate.
   Paint over a state's slots before deleting it.
5. Download **config.caracal**, copy it to the **SD card root**, and restart the
   recorder. The preview and copy button expose the same JSON.

Changes stay in the current browser tab; refreshing resets the editor. State
names and colours are editor labels and are excluded from the device file.

## Supported settings

The editor offers mono or hexaphonic for Raylar and mono or quadrophonic for Evo. The matrix follows `apps/aardwolf/configuration.rs`, not historical bench policies:

| Target | Channels | Rates (kHz) | Encoding |
| --- | --- | --- | --- |
| L4 / Evo | 1 or 4 (quadrophonic) | 16, 32 | FLAC |
| U5 / Raylar | 1 | 2, 4, 8, 16, 32, 48, 96 | FLAC or WAV |
| U5 / Raylar | 6 (hexaphonic) | 2, 4, 8, 16 | FLAC or WAV |

Multichannel means the existing MIC1 FLAC/WAV reference plus CRCL companion
channels. All rates use hardware MDF/DFSDM filtering. Selecting another target
adjusts incompatible audio settings; on Raylar, selecting multichannel from a
high mono rate adjusts to 16 kHz. LED commands outside the new target's range remain
visible and block export until corrected (Evo indices 0–2, Raylar indices 0–4).

Scheduling controls recording and the registered LED/beeper outputs. The live
firmware fixes rate, channel count, and encoding at startup; their optional RPC
dropdowns can only reapply those startup values. See `apps/aardwolf/outputs.rs`,
`crates/services/audio/src/rpc.rs`, and
`crates/services/audiorecorder/src/rpc.rs` for command signatures and bounds.

## Estimates and schedule semantics

- The current comparable CPU measurement is **36.7% mean / 39.1% maximum
  10-second window**, U5 six-channel 16 kHz FLAC + CRCL, 605-second hardware-only
  application screening on 3 December 2026. Source:
  `docs/audio/u5-hardware-only-20261203/README.md` and `combinations.csv`.
  L4 16 kHz FLAC with 2 KiB stream buffers displays **27.6% / 29.0%**
  for mono and **44.5% / 46.1%** for quad; 32 kHz displays **54.1% / 55.2%**
  for mono and **86.5% / 87.9%** for quad, from earlier one-minute laboratory runs on
  4 December 2026 with approximately one-second CPU windows, GPS disabled and
  the SD presence switch bypassed. Other cells display **Not measured**;
  retired software-filter CPU figures are not reused. Supported profiles are
  not necessarily field qualified.
- The audio panel explains that U5 already uses **16 KiB per stream** across
  three streams (48 KiB total); its 512-byte sector size is separate. L4 now
  defaults to 2 KiB stream buffers. An expandable comparison shows the
  L4 2 KiB bench results, including a clean one-minute 32 kHz quad run at
  **86.5% mean / 87.9% peak CPU**. It distinguishes bench results from the
  current GPS/scheduler reference, which has not been recording-qualified;
  buffer size is a firmware setting, not
  a `config.caracal` property. The 4 KiB RAM limit and remaining SD stalls are
  documented with links to `docs/audio/l4-buffers-20261204/README.md` and the
  baseline evidence. The L4 improvement is not assumed to apply to U5.
- Storage uses decimal MB/GB, four bytes per raw scalar sample, and an adjustable
  compressed-payload percentage (default **50%**, an explicit planning
  assumption). FLAC applies it to MIC1 and CRCL to companions; WAV MIC1 remains
  uncompressed. Headers, filesystem overhead, logs, and card reserve are excluded.
- Daily volume uses recording duty after warming one complete schedule cycle,
  applying exit then entry commands at transitions, including wraparound.
  Repeated adjacent states do not rerun commands. Estimates assume successful
  RPCs and device readiness; firmware power/storage/GPS gates still apply.
- Periods align to UTC; weeks start Monday. Months/years use equal elapsed-time
  portions of each calendar period, not fixed days/months. Real GPS time must be
  accepted before commands execute.

## Validation and maintenance

Export is blocked for unsupported audio settings, invalid RPC arguments,
out-of-range revisions, undefined slots, more than 16 states/256 slots, more than
eight commands per chain, more than 256 shared compiled RPC bytes, more than 512
compiled schedule bytes, more than 976 journal payload bytes, or more than 4096
UTF-8 JSON input bytes. Long exports switch to compact JSON when necessary.
Scheduling off emits `"schedule": {"enabled": false}` explicitly.

The firmware validates the file again at startup. A valid SD snapshot replaces
saved settings and is persisted for subsequent boots. The target is selected
in the editor and is not a field in schema 1.

Run the focused checks with Node 22+:

```powershell
rtk proxy node --test Tools/Schedule/ScheduleBuilder/tests/core.test.cjs
rtk proxy node Tools/Schedule/ScheduleBuilder/tests/browser.mjs
rtk proxy node Tools/Schedule/ScheduleBuilder/tests/firmware.cjs
```

The browser check defaults to Chrome on Windows; pass a Chrome/Edge executable
as its first argument to override it. It checks every offered profile, schedule
presets, keyboard/drag/range painting, RPC controls, firmware bounds, responsive
geometry, no external requests, and an actual `config.caracal` download.
Screenshots and the downloaded file are retained in the printed temporary folder.

The firmware contract check needs the Windows Rust host toolchain and the
repository's cached Cargo dependencies. It builds an isolated host utility
offline, seeds its ignored lockfile from the repository lockfile, and submits
57 generated configurations to the actual firmware parser, board capability
validator, and flash encoder. It invokes no RPC handlers or hardware. Build
output goes under the repository's ignored `target/schedule-builder-check`.

`core.js` owns the capability matrix, export schema, byte budgets, and estimates.
`app.js` owns the controls. Update the matrix and command definitions when the
firmware contract changes; keep the core and browser checks aligned.
