# Caracal Evo L4 migration ADRs

New shared application development uses
[Aardwolf common](../ADR-AARDWOLF-COMMON-001.md). The original U5 and L4 apps
remain regression references until the common image is qualified on both boards.

Migration design baseline: 2026-11-23. The migration ADRs remain proposed;
[L4-006](ADR-L4-006-first-led-bring-up.md) defines the first implemented LED
smoke target added on 2026-11-24, with its own validation record.

The STM32U595 Raylar platform remains the upstream development platform and
source of truth. Caracal Evo adds a smaller, explicitly composed feature set
using the same Rust services and formats. The C++/Mbed firmware supplies hardware
reference evidence only.

Read these decisions in order:

| ADR | Scope |
| --- | --- |
| [L4-001: Hardware baseline](ADR-L4-001-hardware-baseline.md) | Device differences, fitted hardware, capability limits and evidence |
| [L4-002: Shared source and build chain](ADR-L4-002-shared-source-and-build-chain.md) | Platform boundaries, Cargo selection, host portability and artifacts |
| [L4-003: Resource and feature profiles](ADR-L4-003-resource-and-feature-profiles.md) | RAM/flash budgets, four-channel audio, codecs and u-blox integration |
| [L4-004: U5 regression and staged bring-up](ADR-L4-004-regression-and-bring-up.md) | Unchanged U5 acceptance suite, build matrix, milestones and rollback |
| [L4-005: Schematic and legacy reference](ADR-L4-005-schematic-and-legacy-reference.md) | Initial pin map, conflicting evidence and hardware verification gates |
| [L4-006: First LED bring-up](ADR-L4-006-first-led-bring-up.md) | Implemented L4 HSE/PLL, Embassy time, GPIO and ST-Link smoke target |
| [L4-007: SDMMC/DMA and exFAT](ADR-L4-007-sdmmc-dma-exfat.md) | L4 card inspection, exclusive file I/O, fresh-mount readback and reset persistence |
| [L4-008: GPS UART, fixes and PPS](ADR-L4-008-gps-uart-fix-pps.md) | Quescan/u-blox M10 identity, NMEA/PUBX/UBX and PB5 pulse qualification |
| [L4-009: Chained capture and time discipline](ADR-L4-009-chained-capture-and-time-discipline.md) | TIM3/TIM2 hardware carry, shared UTC calibration, holdover and anchor resumption |
| [L4-010: Mono DFSDM audio](ADR-L4-010-dfsdm-mono-audio.md) | 16 kHz mono DMA, signed 24-bit PCM, shared AudioSource and RAM/WAV evidence |
| [L4-011: Mono WAV and syslog integration](ADR-L4-011-mono-wav-and-syslog.md) | One-minute SD recordings, two concurrent streams, simulated time and L4 filesystem staging |
| [L4-012: Aardwolf Evo port](ADR-L4-012-aardwolf-evo-port.md) | Real GPS/PPS, mono WAV/syslog, shared calibration and M10 software standby/wake |
| [L4-013: Fault UI, telemetry and audio correction](ADR-L4-013-fault-ui-telemetry-audio.md) | Evo buzzer, latched SD-removal errors, CPU/syslog health, PCM scaling and revised decimation |
| [L4-014: Mono FLAC and CPU comparison](ADR-L4-014-mono-flac-and-cpu.md) | Shared FLAC encoder, L4 memory profile, lossless samples and measured recording load |
| [L4-015: GNSS autodetection](ADR-L4-015-gnss-autodetect.md) | One image detects u-blox generations and selects volatile UART/power commands |
| [L4-016: Four-channel FLAC/CRCL](ADR-L4-016-four-channel-flac-crcl.md) | Synchronous four-filter DMA, shared paired recorder, priority capture, CPU and SD verification |
| [L4-017: Overrun silence recovery](ADR-L4-017-overrun-silence-recovery.md) | Bounded DMA recovery and aligned silence through SD backpressure, with explicit gap diagnostics |

The most consequential correction to the initial brief is **128 KiB physical
SRAM, not 192 KiB**, for the STM32L476RGT6. The flash limit is 1 MiB.
[ST's STM32L476xx datasheet](https://www.st.com/resource/en/datasheet/stm32l476rg.pdf)
defines the device limits; L4-001 records the comparison and L4-003 budgets within
them. KiB and MiB mean powers of 1024 throughout these ADRs.

Existing [repository policies](../../Policy/policy_hierarchy.md) continue to
apply to each included capability. These ADRs propose architectural boundaries
and hardware limits; they do not edit policy defaults or redefine existing U5
target ADRs. Any later target-specific behavioral exception needs a structured
`Policy overrides` entry in that target's ADR.

The first LED image selects its HAL chip at the leaf and preserves existing U5
defaults; L4-006 records why broad U5 manifest extraction is deferred. It does
not complete the full migration baseline. Four-channel recording is implemented in L4-016 after
memory placement, SDMMC, GPS and mono acquisition received separate evidence.
The milestone gates in L4-004 determine when a capability can be called supported.
