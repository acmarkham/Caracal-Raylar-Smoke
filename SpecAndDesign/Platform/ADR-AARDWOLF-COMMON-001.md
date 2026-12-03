# ADR-AARDWOLF-COMMON-001: One application with two board profiles

Date: 2026-11-27

Status: Implemented. On 2026-12-03 the user retired both legacy applications
and renamed the shared application and Cargo package to `aardwolf`.

## Context

The U5 and L4 application forks require features to be ported repeatedly.
Shared service crates alone did not prevent differences in recording policy,
capture-gap handling, telemetry and defaults. The U5 remains the upstream
behavioral baseline; Evo supplies a smaller hardware composition.

## Decision

Use `apps/aardwolf` (`aardwolf` Cargo package) with one firmware entry point
and board-selected compositions. It owns its sources and imports neither
retired variant application. This was introduced as `apps/aardwolf_common`;
the separate U5 and L4 source apps were removed during consolidation.

The user explicitly selected the following cross-merge:

- Enable the L4 silence-gap recovery policy on both boards, while retaining
  error handling for card removal, failed writes and unrecoverable capture.
- Use 16 kHz, mono signed-32-bit lossless MIC1 FLAC and CRCL v2 for all remaining
  channels. Retain U5's six microphones and use four on L4. CRCL uses independent
  in-place rounded shift quantization, temporal prediction/estimated Rice,
  10 retained bits and at least six discarded LSBs in unpacked PCM.
- Retain smaller L4 codec blocks as an explicit RAM exception: FLAC/CRCL 256/256
  versus U5 2048/1024. Identical larger workspaces would exceed the L476 budget.
- Preserve U5 radio, sensors, power/charge/voltage supervision and board controls;
  omit their composition on Evo. Retain L4 receiver autodetection and its power
  wiring. Preserve real GPS/PPS as the default, with explicit laboratory time.

`settings` owns behavior, `profile` owns physical capabilities and workspace
sizes, `recording` owns paired-session policy and gap diagnostics, `capture`
owns packet-to-continuous-timeline publication, and `cpu` owns executor accounting.
The existing service crates remain the single implementations of encoding,
container lifecycle, time calibration, GPS management, logging and storage.
Board modules own actual pin/clock/IRQ setup and supervisor/resource composition.

U5's existing quantified packet gaps now enter the same zero-insertion path as
Evo. Reader retention overruns use the same session policy on both. A hardware
restart with an unquantified epoch still terminates the prefix. Zero PCM feeds
every channel and preserves CRCL/reference alignment and intended file time.
The FLAC metadata and syslog distinguish the substitution policy and gap ranges.

CPU accounting is shared and measures the union of executor polling intervals,
including the L4 interrupt executor, without double-counting nested polls. It
does not claim to attribute bare interrupt cycles before executor entry.

## Build chain

`scripts/build_aardwolf.py` and the existing `firmware.ps1 aardwolf
-BuildOnly` interface build both variants by default. The default editor build
task does too. Cargo runs separately with the appropriate chip feature and
`thumbv8m.main-none-eabihf` or `thumbv7em-none-eabihf` target. Combining both
chip features in one dependency resolution is invalid.

Each successful invocation saves uniquely named ELF/BIN pairs and a manifest
with target/chip/features, GPS mode, source identity and artifact hashes. The
latest manifest changes only after all requested images succeed. Flashing
requires a selected board and checks the saved ELF hash; no probe-derived board
guess is used. Build/run commands select the single `aardwolf` package with
an explicit board feature; the dual builder remains the default entry point.

## Policy overrides

For this new common app, silence recovery from
[L4-017](L4/ADR-L4-017-overrun-silence-recovery.md) applies to U5 as well as L4.
This changes the U5 app's recoverable-loss policy relative to the retired U5
implementation. The agreed L4 reference becomes signed-32-bit
FLAC while retaining its 24 significant microphone bits and the same gain.
The compact Evo workspace, board capabilities, GPS transport and power wiring
remain explicit exceptions to U5's hardware profile. Laboratory time remains
opt-in and does not claim GPS lock, location or valid measured UTC.

## Qualification and retirement

Host tests exercise the same session implementation with four and six channels,
including loss and strict fallback, and check board/profile policy. Build both
default images, test explicit laboratory images, and preserve old-app regression
results. Qualify Evo on the attached target with full SD readback and independent
codec decoding. U5 needs a physical run, including radio, battery and GPS/PPS,
before deleting either variant app or switching deployment expectations.

See the historical [validation](../../apps/aardwolf/VALIDATION-20261127.md) for
the evidence and its limits. The 2026-12-03 consolidation retires the legacy
source apps at the user's request; it does not claim additional hardware
qualification. Developing shared features now targets `apps/aardwolf`.
Historical L4 reports and local evidence are retained in
[`docs/aardwolf_l4`](../../docs/aardwolf_l4/README.md).
