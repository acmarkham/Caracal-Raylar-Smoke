# Aardwolf common reference — 2026-12-04

One shared application, `apps/aardwolf`, built separately for U5 Raylar and
L4 Evo. Exact ELF/BIN images, SHA-256 hashes, toolchain details, dependency lock
and source changes are archived under `firmware-builds/aardwolf/`.
The paired [reference record](../firmware-builds/aardwolf-reference.json)
identifies the exact archived images. Use those images to reproduce the bytes;
the normal builder's `target/aardwolf/firmware/latest.json` advances with builds.

## L4 capabilities

| Startup rate | Mono | Quad |
| --- | --- | --- |
| 16 kHz | MIC1 lossless mono FLAC | MIC1 FLAC + three CRCL companion channels |
| 32 kHz | MIC1 lossless mono FLAC | MIC1 FLAC + three CRCL companion channels |

Select the rate and published channel count in SD-root `/config.caracal`:

```json
{
  "schema_version": 1,
  "audio": { "enabled": true, "sampling_rate_hz": 32000, "channel_count": 4 },
  "recording": { "format": "flac" }
}
```

Use `16000` or `32000` and channel count `1` or `4`. A schedule can be included
in the same file; the existing [minute-cycle example](scheduler/l4-minute/config.caracal)
can use any of these four startup profiles. Configuration and schedules retain
the existing flash journal, checksum validation and GPS gating. Runtime schedule
RPCs can enable/pause recording; rate/channel/format changes require restart
with new startup configuration. Defaults remain 16 kHz quad FLAC+CRCL.

All four hardware DFSDM lanes run synchronously; mono publishes MIC1 only.
The 3.2 MHz PDM clock uses Sinc4, IOSR1, FOSR200/right-shift8 at 16 kHz or
FOSR100/right-shift4 at 32 kHz. Both profiles have the same nominal PCM scale.
There are no software capture filters. FLAC stores signed 32-bit words with
24 significant ADC bits; CRCL retains the existing 10-bit/minimum-shift6 policy.
Both codecs retain their 256-frame block sizes.

Production L4 streams now buffer 2048 bytes each (FLAC, CRCL, syslog). The
5120-scalar source retains 1280 quad frames: 80 ms at 16 kHz or 40 ms at 32 kHz.
Mono retains 5120 frames: 320 or 160 ms. The existing compact GPS resources,
borrowed serial state and disabled detailed profiling remain in use. CPU load
telemetry remains enabled. DMA rejoin timing, file admission, FLAC STREAMINFO,
CRCL capture metadata and scheduler format reporting use the selected rate.

## U5 capabilities

The existing production U5 configuration/rate/channel/container matrix and
radio, battery and sensor composition are retained. Hardware MDF filtering is
used at every supported rate. Both boards use real GPS/PPS; synthetic clocks,
finite recording benches and detailed stage probes are absent from this reference.

## Checks and device handoff

Portable application/configuration/scheduler/RPC/storage tests and both release
builds are checked on the host. The linked L4 RAM use is recorded with the
archived images; its separate 32 KiB SRAM2 stack and linker guards are retained.
32 kHz quad fits the RAM budget, but this reference has not undergone recording
or schedule validation on hardware. Earlier short bench results are documented
in the [2 KiB buffer experiment](audio/l4-buffers-20261204/README.md), including
the limited CPU/latency margin of 32 kHz quad.

Only L4 is flashed and reset. No RTT capture, schedule installation, SD readback,
GPS acquisition check or recording validation is performed. Existing SD files
and the reserved configuration journal are preserved by application-only flashing.
The reference record states whether the connected L4's documented faulty
card-detect switch is bypassed. That feature leaves GPS and scheduling enabled.

Ordinary build command:

```powershell
rtk proxy python scripts/build_aardwolf.py --offline
```

For this L4's existing card-detect workaround, add
`--l4-features bench-sd-detect-bypass`. The 2 KiB production buffer default does
not require a bench feature. The one-minute experiment retains its historical
512-byte baseline unless `bench-l4-sd2k` or `bench-l4-sd4k` is explicitly selected.
