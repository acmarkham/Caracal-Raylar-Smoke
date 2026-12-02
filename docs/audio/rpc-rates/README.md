# U5 RPC sampling-rate recordings

**Validated on the connected U5 via ST-Link on 2026-11-30. All seven recordings
passed in one boot:** 420 seconds of recorded audio, exact sample counts, no
reported capture errors, successful SD readback and strict desktop decoding,
and matching captured/decoded PCM checksums. The target reported
`RPC AUDIO ALL PASS rates=7 seconds=420`.

The [Audio ADR](../../../SpecAndDesign/ADR/services/audio/Service%20Audio.md)
defines the SINC5/reshape profiles and integer FIR decimation. Since 2026-12-01,
DC blocking defaults to the hardware HPF; the `software-dc-blocker` Cargo feature
on `raylar-audio-service` restores the fixed 5 Hz software blocker used in the
2026-11-30 recordings below. Those recordings validate the previous software
mode, not the new hardware default. Rate changes use the shared application RPC
registry and the real `Stm32AudioControl` backend, between stopped recording
sessions.

The target test records **60 seconds of mono, 24-bit FLAC at each rate** on the
connected Raylar U5 board's SD card. An independent AudioSource reader hashes the
PCM. Every closed file is read back from SD and exported over ST-Link RTT with
offsets and a second checksum. The desktop verifier checks FLAC metadata,
strictly decodes the complete file with FFmpeg, and checks the decoded PCM against
the target PCM checksum. This tests capture, rate transitions, encoding and
storage together.

The timestamps are host-provided laboratory time, identified in recording
metadata. This bench test does not wait for GNSS time and does not establish
acoustic SNR/THD from a calibrated sound source.

## Reproduction

From the repository root, with the U5, ST-Link and its SD card connected (Python
with NumPy/SciPy and FFmpeg/FFprobe are required for desktop verification):

```powershell
rtk proxy powershell -ExecutionPolicy Bypass -File scripts/test_rpc_audio.ps1
```

This builds the test, flashes it, records all seven rates, exports the SD files,
and runs desktop verification. Allow time for seven minutes of audio plus
flashing and readback. The firmware preserves existing card files. Changing
rate while capture is enabled is checked to return `ServiceUnavailable`.

The test retains four seconds of PCM at the maximum 96 kHz rate (384,000
samples). This covers cold SD file-creation stalls for both the recorder and the
independent verification reader. The service and filters use static storage;
the bench reuses the existing filesystem backend's allocator.

To repeat desktop verification without flashing:

```powershell
rtk proxy python scripts/verify_rpc_audio.py --log .probe-rs-logs/<session>/target.log
rtk proxy python scripts/audio_rate_filter.py
```

## Recordings and evidence

The [machine-readable validation report](recordings/validation.json) records the
actual byte lengths, sample counts, capture durations, PCM/file checksums,
SHA-256 hashes, hardware settings, SD paths and tested ELF hash.
[Target summary](target-summary.log) retains progress and pass markers without
the bulk RTT data. The complete original log remains in the report's session
directory under `.probe-rs-logs`.

| Rate | Recording | Required samples | Duration |
| --- | --- | ---: | ---: |
| 2 kHz | [2000Hz.flac](recordings/2000Hz.flac) | 120,000 | 60 s |
| 4 kHz | [4000Hz.flac](recordings/4000Hz.flac) | 240,000 | 60 s |
| 8 kHz | [8000Hz.flac](recordings/8000Hz.flac) | 480,000 | 60 s |
| 16 kHz | [16000Hz.flac](recordings/16000Hz.flac) | 960,000 | 60 s |
| 32 kHz | [32000Hz.flac](recordings/32000Hz.flac) | 1,920,000 | 60 s |
| 48 kHz | [48000Hz.flac](recordings/48000Hz.flac) | 2,880,000 | 60 s |
| 96 kHz | [96000Hz.flac](recordings/96000Hz.flac) | 5,760,000 | 60 s |

Host validation commands:

```powershell
rtk cargo test -p raylar-audio-service -p raylar-audiosource -p raylar-audio-recorder-service -p aardwolf-common -p raylar-rpc-service --lib --target x86_64-pc-windows-msvc --locked --offline
rtk cargo test -p raylar-drivers --lib mic_array --target x86_64-pc-windows-msvc --locked --offline
rtk cargo test -p aardwolf-common --lib --features profile-l4 --target x86_64-pc-windows-msvc --locked --offline
```

These pass 66 service/application tests, 9 microphone-driver tests and 26 tests
with the L4 profile. Both U5 and L4 common-firmware release builds also pass.
The wider driver test suite has an unrelated existing failure in
`gps::framer::tests::frames_sentence`; dependency-wide strict Clippy also reports
existing GPS/identity/storage warnings. Clippy on the audio service itself passes.
