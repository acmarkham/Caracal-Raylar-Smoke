# U5 audio scheduling measurements — 2026-12-03

**Historical software-filtered profiles:** superseded by the [hardware-only profiles and retest](../u5-hardware-only-20261203/README.md). CPU measurements and policy exclusions below apply to the old firmware.

Coverage: **28/28 combinations tested**. All requested combinations were exercised.

Measured on the connected Raylar U5 with the existing MIC1 reference and CRCL companions. For six channels, WAV means MIC1 WAV plus five CRCL channels; FLAC means MIC1 FLAC plus five CRCL channels.

These are startup-profile measurements. The current U5 scheduler uses FixedFormatAudio and FixedFormatRecording: it can enable/disable recording, but cannot change rate, channel count or encoding to a different profile at runtime. Policy Allowed below means startup admission, not live profile switching.

The measurements include a WAV progress-reporting fix: the mono WAV writer previously returned no encoded-frame progress, causing the application health supervisor to restart it after five seconds. WAV now reports submitted PCM frames and append elapsed time. The recording bytes and codec choices are unchanged.

The 16 kHz U5 quality profile captures hardware PCM at 32 kHz, then applies a 95-tap /2 FIR on every selected channel. This differs from the W3 deployment firmware built on 2026-11-26, which captured directly at 16 kHz with no software FIR. The six-channel filter loop measured about 25.5 ms per 50 ms packet (approximately 51% elapsed duty), which largely explains this matrix's 84.6% CPU versus W3's 33.5% median / 35.5% maximum. The elapsed-duty subtraction is approximate; it is not a controlled A/B stage CPU measurement. See [W3 comparison data](w3-cpu-comparison.json) and the [quality-profile rationale](../../../SpecAndDesign/ADR/services/audio/Service%20Audio.md).

The finite laboratory adapter uses the real application capture, filters, codecs, 192,000-scalar PCM ring, 16 KiB per-stream storage buffers, syslog, radio and sensor tasks. Synthetic UTC and the external-power bypass are explicit bench settings. Startup settings and the stored schedule are retained; the bench suppresses schedule dispatch and overrides the profile in RAM. Excluded profiles bypass deployment validation only in this adapter.

CPU is the existing executor-union measurement in ten-second windows entirely inside recording. The inherited log text says cadence_s=60; window_ms is authoritative (approximately 10,000 ms). This is not an independent hardware CPU/power measurement. CPU mean is weighted by reported window duration.

For combinations tested more than once, the table uses the longest run for mean CPU and duration, and the worst observed maxima across all retained runs for headroom. Full per-run measurements remain in runs.csv.

The bench also mirrors syslog to RTT and samples diagnostics more often than production; reported CPU includes this measurement load.

Codec and append maxima are elapsed times, including executor yields, preemption and storage-lock waits. Do not sum these spans to estimate CPU use. The tested capture path uses the default hardware high-pass filter.

Backlog is interleaved scalar samples divided by the 192,000-scalar capacity. Runs with producer_peak_scalars also observe backlog immediately after each published capture packet, including storage stalls. Earlier runs observe post-call and paired lifecycle backlog only and can understate the instantaneous peak. See runs.csv for measurement availability, retention time, timing maxima and exact ELF hashes.

A candidate requires no reported loss, capture restart, capture/audio/storage error, or fault, plus at least one rotation. Rotation evidence combines RTT markers and cumulative successful file-close counts; raw RTT can omit a burst of messages. The provisional headroom rule is peak ten-second CPU below 70% and observed backlog below 50%. These thresholds are conservative screening choices, not a long-duration reliability certification. Policy-blocked profiles remain unavailable to normal startup configuration and scheduling regardless of a laboratory pass.

| Rate kHz | Channels | Encoding | Target s | Policy | CPU mean / max % | Observed backlog % | Codec / append max ms | Rotations | Assessment |
| ---: | ---: | --- | ---: | --- | ---: | ---: | ---: | ---: | --- |
| 2 | 1 | FLAC | 125 | Allowed | 17.8 / 17.9 | 0.05 | 13.9 / 12.1 | 2 | Provisional candidate; short pass |
| 2 | 1 | WAV | 125 | Allowed | 16.8 / 16.9 | 0.09 | 0.0 / 66.4 | 2 | Provisional candidate; short pass |
| 4 | 1 | FLAC | 125 | Allowed | 18.4 / 18.5 | 0.21 | 16.6 / 66.3 | 2 | Provisional candidate; short pass |
| 4 | 1 | WAV | 75 | Allowed | 16.5 / 16.7 | 1.17 | 0.0 / 67.9 | 1 | Provisional candidate; short pass |
| 8 | 1 | FLAC | 75 | Allowed | 19.5 / 19.6 | 0.42 | 12.6 / 68.1 | 1 | Provisional candidate; short pass |
| 8 | 1 | WAV | 75 | Allowed | 16.0 / 16.1 | 1.27 | 0.0 / 66.8 | 1 | Provisional candidate; short pass |
| 16 | 1 | FLAC | 75 | Allowed | 21.5 / 21.6 | 0.83 | 12.4 / 64.1 | 1 | Provisional candidate; short pass |
| 16 | 1 | WAV | 75 | Allowed | 15.2 / 15.6 | 1.48 | 0.0 / 72.7 | 1 | Provisional candidate; short pass |
| 32 | 1 | FLAC | 75 | Allowed | 26.0 / 26.1 | 1.67 | 12.8 / 72.5 | 1 | Provisional candidate; short pass |
| 32 | 1 | WAV | 75 | Allowed | 13.1 / 13.4 | 1.90 | 0.0 / 72.8 | 1 | Provisional candidate; short pass |
| 48 | 1 | FLAC | 305 | Allowed | 40.7 / 41.7 | 2.50 | 37.4 / 76.2 | 5 | Candidate; 5-min check passed |
| 48 | 1 | WAV | 75 | Allowed | 18.2 / 18.5 | 2.50 | 0.0 / 68.0 | 1 | Provisional candidate; short pass |
| 96 | 1 | FLAC | 75 | Allowed | 86.0 / 86.7 | 5.60 | 43.5 / 67.2 | 1 | Failed |
| 96 | 1 | WAV | 75 | Allowed | 33.0 / 33.4 | 5.83 | 0.0 / 67.8 | 1 | Failed |
| 2 | 6 | FLAC + CRCL | 75 | Blocked | 84.8 / 85.0 | 2.50 | 162.9 / 96.1 | 1 | Experimental; policy blocked |
| 2 | 6 | WAV + CRCL | 75 | Blocked | 83.9 / 84.0 | 2.81 | 111.8 / 139.5 | 1 | Experimental; policy blocked |
| 4 | 6 | FLAC + CRCL | 75 | Blocked | 84.8 / 85.0 | 5.00 | 157.5 / 96.0 | 1 | Experimental; policy blocked |
| 4 | 6 | WAV + CRCL | 75 | Blocked | 83.0 / 83.2 | 5.00 | 106.9 / 142.4 | 1 | Experimental; policy blocked |
| 8 | 6 | FLAC + CRCL | 75 | Allowed | 84.3 / 84.4 | 7.50 | 111.1 / 81.1 | 1 | Limited CPU reserve; short check passed |
| 8 | 6 | WAV + CRCL | 75 | Allowed | 81.1 / 81.5 | 7.50 | 67.4 / 99.4 | 1 | Limited CPU reserve; short check passed |
| 16 | 6 | FLAC + CRCL | 605 | Allowed | 84.6 / 85.8 | 12.50 | 98.9 / 118.7 | 10 | Limited CPU reserve; 10-min check passed |
| 16 | 6 | WAV + CRCL | 75 | Allowed | 77.3 / 77.7 | 11.80 | 59.7 / 97.7 | 1 | Limited CPU reserve; short check passed |
| 32 | 6 | FLAC + CRCL | 75 | Blocked | 86.4 / 87.4 | 16.80 | 67.4 / 79.4 | 1 | Experimental; policy blocked |
| 32 | 6 | WAV + CRCL | 75 | Blocked | 71.0 / 71.5 | 16.80 | 43.9 / 84.7 | 1 | Experimental; policy blocked |
| 48 | 6 | FLAC + CRCL | 75 | Blocked | 98.4 / 98.4 | 100.00 | 77.2 / 70.7 | 1 | Failed |
| 48 | 6 | WAV + CRCL | 75 | Blocked | unavailable | 99.00 | unavailable | 0 | Failed |
| 96 | 6 | FLAC + CRCL | 75 | Blocked | unavailable | 100.00 | unavailable | 0 | Failed |
| 96 | 6 | WAV + CRCL | 75 | Blocked | unavailable | 100.00 | unavailable | 0 | Failed |

Failed recording diagnostics (capture frame counts are at the hardware capture rate):

- 1ch-96000Hz-flac-75s: audio errors 31, missing capture frames 38400, reader-dropped scalars 0, capture restarts 0, storage flags 0.
- 1ch-96000Hz-wav-75s: audio errors 36, missing capture frames 0, reader-dropped scalars 0, capture restarts 0, storage flags 0.
- 6ch-48000Hz-flac-75s: audio errors 0, missing capture frames 0, reader-dropped scalars 19828482, capture restarts 0, storage flags 0.
- 6ch-48000Hz-wav-75s: audio errors 1, missing capture frames 0, reader-dropped scalars 181248, capture restarts 1, storage flags 0.
- 6ch-96000Hz-flac-75s: audio errors 1, missing capture frames 0, reader-dropped scalars 309505, capture restarts 2, storage flags 0.
- 6ch-96000Hz-wav-75s: audio errors 1, missing capture frames 1600, reader-dropped scalars 193920, capture restarts 0, storage flags 0.

The mono 96 kHz logs include DMA notification gaps. WAV also reports capture errors despite moderate CPU use and low PCM-ring occupancy. Capture scheduling and buffer service deadlines therefore need to be checked alongside average CPU and the large PCM ring. A zero reader-loss counter does not establish zero capture loss.


SD readback: **passed**; 109 files, 174,697,398 bytes, 30 per-run byte-total comparisons. Declared discontinuity closures: 3. See [readback.json](readback.json). Files were read to EOF; container sizes, headers and paired frame/byte totals were checked. Encoded payloads were not fully decoded to PCM, and valid fault closures do not turn failed recording tests into passes.


**Normal GPS firmware restored; existing settings preserved with audio off, as requested.** GPS/PPS and saved scheduler transitions were observed. Saved schedule revision: 2026120201 (the LED/beeper test). The raw restore capture had initially expected an audio rotation; that marker was inapplicable with audio disabled. It was stopped gracefully after the configuration and GPS were confirmed. See [restoration status](restoration.json) and [capture log](evidence/restore.log).


Raw logs, per-run JSON and local frozen ELFs are under evidence/. Scheduling table: [combinations.csv](combinations.csv), [combinations.json](combinations.json). Full run history: [runs.csv](runs.csv), [runs.json](runs.json). Regenerate with `rtk proxy python scripts/u5_audio_matrix_report.py`.

Host validation: 83 Rust tests, 8 Python harness/verifier tests, and both normal firmware release builds passed. See [validation.json](validation.json) and [production build identity](production-build.json).

## Reproduction

```powershell
rtk proxy python scripts/build_aardwolf.py --board u5 --u5-features bench-u5-matrix --offline
rtk proxy python scripts/u5_audio_matrix.py --elf <frozen-bench-elf> --seconds 75
rtk proxy python scripts/u5_audio_matrix_report.py
```

Every image is programmed and verified in one debugger session by default. The optional --fast-profile-switch reconstructs and verifies the complete 16 KiB flash erase region containing the profile parameters, then resets and attaches to the identical application code. This faster method was used for part of the sweep, but this Windows/ST-Link connection twice became unavailable between profiles (reset not supported by WinUSB), requiring USB reconnection. The runner retains completed cases. Each result retains its exact patched ELF hash and programming commands. Create evidence/pause-after-profile to stop the runner after a recorder closes. The runner resumes completed cases with at least the requested duration.

Measurements use ambient laboratory sound, this particular SD card and bench power. They do not cover all acoustic inputs, card models, ageing/full/fragmented media, temperature, brownouts, or multi-day operation. GNSS acquisition/calibration load is absent with synthetic time. On-card bench timestamps are synthetic; use host started_utc for test chronology. A short pass is evidence for further deployment testing, not proof of long-term reliability.
