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

## Agreed feature merge

| Behavior | U5 Raylar | L4 Evo |
| --- | --- | --- |
| Capture | MIC1â€“MIC6 at 16 kHz | One or four published channels from DFSDM at 16 or 32 kHz, selected at startup |
| Reference | MIC1 lossless signed-32-bit mono FLAC | Same; the ADC's 24 significant bits remain right-justified in the signed word |
| Companions | Five channels, cheap CRCL v2 | Three channels for quad; no companion for mono |
| CRCL policy | Independent rounded shift, temporal Rice, 10 retained bits, minimum shift 6 | Same |
| FLAC/CRCL blocks | 2048 samples / 1024 frames | 256 / 256, explicitly retained for RAM |
| File rotation | Paired minute-long files plus concurrent syslog | Same |
| Known forward audio loss | Aligned silence in all channels; gap ranges logged | Same |
| Hard write/capture failures | Existing error/supervision path | Existing latched red LED/error buzzer |
| Radio, inertial sensors, battery management | Existing U5 composition | Compiled out of the composition |
| GPS | Existing U5 transport/PPS/power wiring | Existing u-blox autodetection, chained capture and software standby |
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
