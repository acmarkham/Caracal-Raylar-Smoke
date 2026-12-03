# Common Aardwolf qualification — 2026-11-27

Historical report: package names and paths below describe the 2026-11-27
layout. The shared app is now `apps/aardwolf` (Cargo package `aardwolf`);
use [README](README.md) for current commands.

The user approved common silence recovery, 16 kHz signed-32-bit mono MIC1 FLAC,
cheap CRCL v2 for the remaining channels, and smaller L4 codec blocks for RAM.
The agreed feature table and build commands are in [README](README.md).

## Builds and regression

Both production targets build from `aardwolf-common` through the same default
builder and through `firmware.ps1 aardwolf_common -BuildOnly`. Each invocation
produces U5 and L4 ELF/BIN pairs and hashes in a unique manifest directory.
The default production manifest has real GPS enabled on both. Explicit local
time also builds for both boards, without bypassing U5 battery policy.

Portable common-app tests pass for:

- U5/default host profile: 18 tests.
- Compact L4 host profile: 22 tests.
- Strict-audio comparison: 18 tests.

They exercise the same paired `Session` with four and six channels, forward
packet loss, exact reference PCM after a retention gap, shared gap ranges,
backwards timestamps, timeline re-anchoring without resetting absolute frame
identity, strict fallback, board capability/profile differences, common codec
settings and the inherited policy/GNSS/UI tests.

The retained U5 and L4 app libraries plus recorder service pass 43 tests. The
existing twelve paired gap fixtures independently decode correctly through Xiph,
FFmpeg and CRCL; all 24 saved six-channel golden fixture files are byte-identical.
The retained U5 Aardwolf release image also builds. All 41 legacy app Rust,
manifest and linker files match the source checksums taken before this merge;
neither variant application's implementation was edited or removed.

Python syntax, common Rust formatting, task JSON, PowerShell parsing and
`git diff --check` pass. The common package is excluded from old root default
member selection so adding it does not select another HAL in legacy checks.
Only a read-only next-source-frame accessor was added to the shared recorder
service; its default policy and existing app callers are unchanged.

## L4 hardware

The connected STM32L476RG Evo was flashed and verified over ST-Link at 100 kHz.
GPS is absent. Hardware images use the explicit laboratory clock, mark UTC
unknown, and keep GPS off. Existing card contents are retained; nothing is
formatted, repaired or deleted.

`common-glitches-01` uses the common capture publisher, recording session, CPU
accounting and signed-32-bit FLAC profile, with the compact fixture workspace.
It injects a 100 ms DMA-consumer pause after three recording seconds and a
1500 ms audio append delay across the first minute boundary.

- All four HAL DMA readers overran and rejoined together. The producer inserted
  1664 silence frames at source frame 48052, preserving the sample timeline.
- The delayed append measured 1504311 us. Both minute pairs closed with exactly
  960000 frames per lane. Reader-padding intervals on either side of the
  boundary are recorded in syslog.
- A fresh filesystem mount read every byte of all four audio files and the new
  syslog, matching write-time hashes, completion/frame records and log sequences.
- No logging drops, truncations or write failures were reported. Stack guard
  remained intact; final high-water bound was 29432/32768 bytes.
- The complete active CPU window measured 64.9%; the startup window is excluded.
- The exported microphone fixture independently passes Xiph CRC checking,
  Xiph/FFmpeg exact signed-32-bit reference decoding, and correct CRCL rounding
  on three distinct side microphones.

The frozen bench ELF SHA-256 is
`4954647337d1ac588e912dddd7efb350bfbead6e98be4b4aa34690304cef7157`.
Raw RTT, exact ELF, capture metadata, codec fixture and decode report are retained
under `evidence/common-glitches-01.*` (local, ignored build evidence).

`common-continuous-01` then flashed the continuous local-time image with the
larger 6144-scalar source and no fault injection. It recorded two additional
960000-frame pairs and opened the third before clean monitor detach. The full
active CPU window measured 60.0%; logging reported zero drops, truncations or
errors. Maximum append was 48793 us, source backlog 4416/6144 scalars, and IRQ
timestamp jitter 7 us. Observed stack bound was 29024/32768 with its guard intact.
It is left recording with fake GPS. The final production build is archived
separately and retains real-GPS defaults; building does not flash it.

The continuous ELF SHA-256 is
`64799d99a172ccac964a3ec8edd770e96bb30c9c38d001c02c01ff5aac86ee87`.
Capture metadata confirms graceful USB release. The final dual production
manifest is located by `target/aardwolf-common/firmware/latest.json`; acceptance
checks verify both ELF/BIN hashes, ARM ELF headers and real-GPS mode, and confirm
that an invalid board-feature override cannot replace that manifest.

These CPU figures come from different recordings and bench/continuous
workspaces; they are not a controlled before/after performance comparison.

## Remaining hardware gate

At the initial merge no U5 was connected, so U5 qualification was limited to
compilation and host tests. The first subsequent hardware boot is recorded below.
Before retiring either legacy app, run the common U5 image on its board and
qualify acquisition, rotation/recovery, PPS calibration and standby, radio,
battery/voltage/charge supervision, sensors and UI. The common L4 GPS transport
also needs a real receiver regression after this restructuring. Its transport
and thresholds are retained, but fake-GPS audio qualification cannot prove GPS
hardware operation. The old apps remain available throughout that qualification.

## U5 first production flash

At 10:47 UTC on 2026-11-27, the connected ST-Link V2-1 identified the Cortex-M33
over SWD and flashed the common U5 production image for STM32U595VJ. Flash
verification succeeded. The frozen ELF SHA-256 is
`a156ce561871c5656e5105a7c718182b44515f44f4fca764dbd3f4f38ba459c6`.
This is the `board-u5` release image with real GPS and ordinary battery/radio
policy, without laboratory or external-power bypass features.

RTT confirms application boot, radio/SD diagnostic features enabled, ADC setup,
card detection, successful 24 MHz SD initialization, a 128177930240-byte card
and exFAT volume detection. No panic or startup error appeared during the
70-second observation following boot. The monitor released USB cleanly and the
firmware was left running. Evidence is in `evidence/u5-first-flash/`.

This verifies flashing and basic startup, not GPS lock, audio recording,
minute rotation, radio exchange, or battery/sensor accuracy. Those remain the
U5 hardware qualification gate before retiring the legacy apps.
