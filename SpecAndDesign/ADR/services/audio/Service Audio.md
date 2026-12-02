# ADR: Audio Recorder Service

Shared behaviour defaults: [Audio](../../../Policy/audio.yaml) and [Storage](../../../Policy/storage.yaml).
Target exceptions use the [policy override format](../../../Policy/policy_hierarchy.md).
This ADR defines mechanisms and ownership; its illustrative values do not override policy.

## Constraints
Read
ADR\common\AGENTS.md
before planning and implementing

---

# Context

The firmware acquires timestamped PCM audio through the `AudioSource` meta-driver.

`AudioSource` owns the shared audio timeline and allows multiple independent consumers to access the same audio stream without additional copying.

One such consumer is the Audio Recorder Service, whose responsibility is to persist recordings to storage.

The firmware also contains:

* **Storage Service** – manages files, directories, buffering and stream materialisation.
* **Time Service** – provides UTC time.
* **Location Service** – provides the latest location estimate.
* **Logging Service** – system diagnostics.
* **Neural Detector Service** – performs inference on the same audio stream.

Storage is intentionally content-agnostic and operates only on opaque byte streams. It should not understand audio formats such as WAV.

The initial recording format will be WAV, however future container formats (e.g. FLAC or raw PCM) should be possible without modifications to the Storage Service.

---

# Decision

Introduce an **Audio Recorder Service** responsible for converting PCM audio from `AudioSource` into an audio container and streaming the resulting bytes to Storage.

The recorder owns all recording-specific state and all knowledge of audio container formats.

```
                 AudioSource
                      │
               Timestamped PCM
                      │
                      ▼
          +----------------------+
          | Audio Recorder       |
          |----------------------|
          | Recording State      |
          | WavContainer         |
          | Metadata             |
          +----------------------+
                      │
                 Byte Stream
                      │
                      ▼
             Storage Service
```

Storage remains unaware of the recording format.

---

# Responsibilities

The Audio Recorder Service is responsible for:

* subscribing to `AudioSource`
* managing recording sessions
* selecting the audio container implementation
* collecting recording metadata
* constructing recording headers
* streaming encoded bytes to Storage
* finalising recordings
* determining recording boundaries
* implementing recording policies
* starting new streams
* finalising completed streams

The recorder owns all knowledge relating to audio recording and the logical recording lifecycle.

---

# Non-Responsibilities

The recorder is **not** responsible for:

* microphone hardware
* DMA
* audio buffering
* audio distribution
* filesystem management
* file naming
* directory management
* storage buffering
* neural network inference

Those responsibilities belong to other system components.

---

# Container Ownership

The recorder owns the selected audio container.

Initially:

```
AudioRecorder

├── Recording State
├── WavContainer
└── Storage Stream
```

The selected container's lifetime is an internal implementation detail of the
recorder. Reusable encoding can be delegated to an additional codec service,
as defined for FLAC in the companion ADR.

Storage never exposes APIs such as:

```
make_wav_header(...)
make_flac_header(...)
```

Adding a new container format changes the recorder and its selected codec.
Storage may expose generic naming data and byte rewrites, but never gains
knowledge of container headers or audio encoding.

---

# Recording Metadata

Recording metadata originates from other services.

Examples include:

* recording start time
* GPS location
* firmware version
* device identifier

When a recording begins, the recorder snapshots the required metadata.

```
Time Service
      │
Location Service
      │
Device Information
      │
      ▼
RecordingMetadata
      │
      ▼
Audio Recorder
```

The metadata is passed to the selected container implementation when constructing the recording header.

Storage never interprets this metadata.

---

# Storage Interface

Storage exposes a generic stream interface.

Conceptually:

```text
stream = storage.begin_stream(
    StreamKind::Audio,
    StorageLayout::HourlyFolders,
)

stream.write(bytes)

stream.finish()
```

The Storage Service does not own stream lifetime.

Instead, it materializes logical streams into persistent filesystem objects.

Storage is responsible for:

* creating files
* generating filenames
* selecting directory hierarchy
* filesystem interaction
* buffering
* flushing
* retries
* closing completed streams

Storage does not determine when a stream begins or ends.

---

# Storage Layout

Although producers own stream lifetime, Storage continues to own how streams are represented within the filesystem.

When a producer creates a stream, it specifies a storage layout describing how that stream should be materialized.

For example:

```rust
storage.begin_stream(
    StreamKind::Audio,
    StorageLayout::HourlyFolders,
)
```

Possible layouts might include:

* Flat
* DailyFolders
* HourlyFolders
* MissionFolders

The selected layout determines:

* directory hierarchy
* filename generation
* filename uniqueness
* filesystem-specific conventions

The producer remains unaware of the resulting filenames and directory structure.

This allows filesystem organization to evolve independently of producer logic.

---

# Recording Lifecycle

A recording session follows the lifecycle:

```
Begin Recording

↓

Snapshot metadata

↓

Create container

↓

Write initial header

↓

Consume PCM from AudioSource

↓

Encode into byte stream

↓

Write to Storage

↓

Finalise container

↓

Close stream
```

The recorder maintains all recording state associated with this lifecycle.

---

# Stream Lifecycle

Logical stream boundaries are owned by the producer.

For audio recordings, the producer is the Audio Recorder Service.

The recorder determines when a recording should begin or end based on its own recording policy.

Typical policies include:

* rotate every hour
* rotate every ten minutes
* continuous recording
* event-driven recording

Because the recorder owns the relationship between sample count, sample rate and absolute time, it can terminate recordings on an exact sample boundary.

When a recording boundary is reached, the recorder:

1. finalises the current container;
2. finishes the current Storage stream;
3. requests a new Storage stream;
4. begins a new recording.

Storage does not request stream rotation.

This removes the need for lifecycle callbacks from Storage to producers.

---

# WAV Container

The initial implementation uses a WAV container.

The recorder:

1. writes a placeholder header;
2. streams PCM data;
3. finalises the WAV header when recording ends;
4. requests header patching through Storage if required.

Storage remains unaware that the stream contains a WAV file.

---

# Future Containers

The recorder is designed to support additional container implementations.

The [Minimal FLAC Encoder Service ADR](Service%20FLAC%20Encoder.md) defines the
heapless mono FLAC codec, fixed prediction and Rice coding, bounded workspace,
desktop interoperability, and the generic naming/finalization adapter changes
needed for FLAC. The codec is an additional service crate invoked by the recorder;
the recorder retains container selection and recording lifecycle ownership.

Possible future formats include:

* FLAC
* raw PCM
* Opus
* RF64

Supporting a new container changes the recorder and its selected codec service.
The Storage Service remains content-agnostic; the companion FLAC ADR describes
the generic naming and finalization adapter changes needed by the current
WAV-specific implementation.

---

# Alternatives Considered

## Storage Generates WAV Files

Rejected.

This couples Storage to audio-specific knowledge and violates its role as a generic persistence service.

Adding new recording formats would require modifications to Storage.

---

## Recorder Writes Files Directly

Rejected.

This duplicates filesystem functionality already provided by Storage and weakens separation of concerns.

---

## Recorder Operates on DMA Buffers

Rejected.

The recorder should consume audio from `AudioSource`, not directly from hardware.

This decouples recording from DMA implementation details and allows multiple independent consumers to process the same audio stream.

---

# Consequences

## Advantages

* Clear separation between recording and persistence.
* Storage remains content-agnostic.
* Audio format knowledge is isolated within the recorder.
* Future container formats can be added without modifying Storage.
* Recording metadata has a single owner.
* Recording lifecycle is encapsulated within one service.
* The recorder can coexist with other `AudioSource` consumers such as neural detectors or streaming services.
* Sample-accurate recording boundaries.
* Producers determine stream boundaries using domain-specific knowledge.
* Storage no longer requires lifecycle callbacks.
* Filesystem organization remains centralized.
* Stream lifecycle and filesystem representation are cleanly separated.
* Storage API is simpler and more generic.

## Disadvantages

* The recorder owns container lifecycle management.
* Header finalisation requires coordination with Storage.
* Recording state is more complex than a simple byte forwarding task.
* Stream segmentation logic moves into each producer.
* Producers requiring automatic segmentation must implement their own lifecycle policy.

---

# Design Principles

1. **The recorder owns recording semantics.** Audio formats, metadata and container generation belong exclusively to the Audio Recorder Service.

2. **Storage owns persistence.** Filesystem operations, filesystem representation and persistence remain the responsibility of the Storage Service.

3. **Producers own logical streams.** Producers determine when streams begin and end according to their own domain-specific semantics. Storage materializes those streams into filesystem objects but does not determine their boundaries.

4. **Separate logical streams from filesystem representation.** Producers own the semantics and lifecycle of streams. Storage owns how those streams are represented on persistent media, including filenames, directory layout and filesystem conventions.

5. **AudioSource owns audio distribution.** The recorder consumes timestamped PCM from `AudioSource` rather than interacting with microphone hardware.

6. **Containers are replaceable.** Recording formats are internal implementation details of the recorder and may evolve independently of Storage.

7. **Services own domain knowledge.** Each service is responsible only for concepts within its own domain, minimising coupling between the recording and storage subsystems.


# Implementation Specifics

The audiorecorder should be implemented under crates/services/audiorecorder

Implementation should be:
* Be heapless.
* Require no dynamic allocation.
* Require minimal RAM.
* Cohesive and coherent, with small blocks preferred over extensive abstractions
* Respect low-power embedded async patterns

The audio recorder determines file boundaries from its recording policy and exact sample count. It finalises the current stream and explicitly begins the next one.

The storage service currently also has a stub which should be removed in lib.rs:
```
/// Placeholder for the recording service's future WAV metadata implementation.
///
/// Audio remains opaque to storage; the recording service can populate and
/// append a header through this stable hook later.
pub const fn make_wavfile_header() -> &'static [u8] {
    &[]
}
```

# Runtime sampling rates and quality profiles (2026-11-30)

The Audio Service exposes `audio.set_sampling_rate(uint32_t frequency_hz)` through
the [static RPC service](../rpc/Service%20RPC.md). Supported output rates are
**2, 4, 8, 16, 32, 48 and 96 kHz**. Rate changes are supported between recording
sessions. The Audio Service owns capture configuration and PCM conversion; the
Audio Recorder continues to own containers and recording boundaries.

## Definition of the quality preference

For the U5 board's existing **96 MHz PLL3-Q MDF kernel**, choose profiles in this
order: exact requested rate; full-scale-safe CIC arithmetic; SINC5 with the
reshape filter enabled; microphone high-performance mode; then the largest exact
CIC decimation satisfying those constraints. Keep that kernel clock stable so a
sampling-rate RPC does not disturb other clock consumers.

ST's [AN5795 hardware-filter discussion](https://www.st.com/content/st_com/en/technical-documents/an5795-how-to-use-multifunction-digital-filter-mdf-to-capture-sound-on-stm32-mcus-stmicroelectronics_asset/chunk-003-topic-an5795-full-hardware-configuration.html)
documents the full-scale SINC5 limit of 32 and the reshape filter's useful-band
and rejection benefits. Do not reuse the legacy SINC5/R50 exception for these
profiles: attenuation after the CIC cannot recover a wrapped CIC result.
The [IM69D129FV01 datasheet](https://www.infineon.com/assets/row/public/documents/30/49/infineon-im69d129f-datasheet-en.pdf)
specifies separate high-performance clock bands of 1.9–2.6 and 2.9–3.4 MHz;
the gap between them must not be treated as a valid operating range.

At the lower output rates, keeping the microphones in high-performance mode
requires a higher hardware PCM rate followed by an antialias filter. Merely
discarding PCM samples would alias microphone noise and out-of-band signals.
Keeping high-performance PDM capture at the lower rates consumes more power
than the legacy low-power microphone presets; this profile explicitly prioritises
audio quality.

| Output kHz | Hardware PCM kHz | PDM MHz | SINC5 decimation | Reshape | Software FIR decimation | CIC scale dB |
| --- | --- | --- | --- | --- | --- | --- |
| 2 | 32 | 3.2 | 25 | /4 | /16 | −18.1 |
| 4 | 32 | 3.2 | 25 | /4 | /8 | −18.1 |
| 8 | 32 | 3.2 | 25 | /4 | /4 | −18.1 |
| 16 | 32 | 3.2 | 25 | /4 | /2 | −18.1 |
| 32 | 32 | 3.2 | 25 | /4 | /1 | −18.1 |
| 48 | 48 | 1.92 | 10 | /4 | /1 | +21.6 |
| 96 | 96 | 1.92 | 5 | /4 | /1 | +51.7 |

The 32 kHz capture family uses PROCDIV=/2 and CCKDIV=/15. The 48/96 kHz
profiles use PROCDIV=/5 and CCKDIV=/10. CCKDIV has only four bits (/1–16), so
the effective total divider of 50 must be factored across both fields; writing
25 into CCKDIV would truncate it and run the microphones at the wrong rate.

The different SCALE settings approximately compensate the `R^5` CIC gains while
retaining approximately 7 dB of signed-24-bit output headroom, rather than adding
rate-dependent recording gain. Both PDM clock choices are high-performance modes.
The 48/96 kHz profiles use 1.92 MHz because the fixed 96 MHz kernel and integer
dividers cannot generate an exact 3.072 MHz PDM clock. These are quality choices
under the stated clock constraints, not a claim that every possible clock tree
or filter design has been acoustically optimized.

Software decimation consists of up to four cascaded /2 stages. Each uses a
symmetric 95-tap Kaiser halfband FIR, unity DC gain and Q30 coefficients with
64-bit accumulation. The checked-in coefficients are generated and verified by
`scripts/audio_rate_filter.py`: each stage has less than 0.002 dB ripple through
0.20 cycles/input and more than 85 dB rejection from 0.30 cycles/input. Stages
retain their state across DMA blocks. The retained low-rate passband extends
through 0.4 times the output rate; the transition band is centred on the new
Nyquist limit. This filtering precedes FLAC encoding and is the defined PCM conversion;
FLAC preserves the resulting integer samples exactly.

Default to the hardware HPF for these profiles (updated 2026-12-01). Its lowest
corner is proportional to hardware PCM rate: approximately 20 Hz for the 32 kHz
capture family, 30 Hz at 48 kHz and 60 Hz at 96 kHz. Accept this higher rolloff
to avoid software DC-blocking work. The `software-dc-blocker` Cargo feature on
`raylar-audio-service` bypasses the hardware HPF and restores the fixed 5 Hz,
integer one-pole IIR DC blocker after PCM decimation. The common application
forwards the same feature; the selection applies to startup and RPC rate changes.
`PcmFilter` follows the profile's hardware HPF flag so only one DC-blocking stage
is active. FIR antialias decimation remains necessary for lower output rates in
both modes. Keep at least one second of
preroll out of the recorded files so microphone startup, FIR history and DC
estimation can settle. SATF/CKABF status is acknowledged after publication so a
startup flag does not remain latched through every subsequent frame; fresh
saturation and DMA/reshape overruns during a recording fail validation.

## Changing rate without mixing formats

1. Finish and close the active recording, then drop its AudioSource reader and
   any other readers.
2. Invoke `audio.set_enabled(false)` and await the microphone driver's stopped
   acknowledgement. This is an asynchronous hardware stop following a synchronous
   control request.
3. Invoke `audio.set_sampling_rate(rate)`. The synchronous RPC validates the
   profile, rejects active capture/readers, resets the PCM timeline, and installs
   the validated configuration for the next capture epoch. Rejected changes
   preserve the current configuration.
4. Invoke `audio.set_enabled(true)`. The DMA owner applies the configuration before
   starting filters. The PCM producer resets its per-channel FIR/DC state for
   the new epoch and publishes timestamps at the new **output** rate.
5. After preroll, create a new recorder whose codec rate matches AudioSource and
   invoke `recording.set_format(RecordingFormat::Flac)` before starting it.

`AudioSource::reconfigure_stopped` rejects a format change while any reader is
registered. Thus an existing recorder cannot silently observe a different rate
under an old FLAC header. The U5 adapter is `Stm32AudioControl`; fixed-format
applications can continue to use `FixedFormatAudio`. Channel-count changes and
automatic interruption/restart of active recording sessions are separate work.
L4 uses a different capture backend and does not acquire U5 MDF support from
these profiles.

### Startup configuration and array throughput

The [Configuration Manager](../config/service%20config.md) selects the U5 output
rate, channel count, enabled state and recording container before capture or
recorder workers start. The same quality profiles and per-channel PCM filters
are used for mono and synchronous array capture. Board policy rejects combined
settings beyond the admitted resource budget before any setter executes.

The FIR implementation uses mirrored history and the 24 nonzero symmetric tap
pairs. A checked 32-bit pair sum uses native 32-by-32 multiplication; a cold
wide-arithmetic path retains exact behavior for arbitrary full-width inputs.
Host tests compare every output against direct 95-tap convolution across ring
wraps and overflow cases. Filter coefficients, rounding and signal response are
unchanged. STM32 streaming kernels reside in `.data.audio_filter`, copied to
executable SRAM by normal Cortex-M startup, to avoid flash wait states consuming
the array's capture/encoding budget.

## RPC recording acceptance test

`servicetests/rpc/audio_rates.rs` uses the shared firmware RPC registry and real
U5 microphone, AudioSource, FLAC recorder, Storage Service and SD card. In one
boot it changes rate through RPC and records one minute of mono, 24-bit FLAC at
each of the seven rates. It uses a host-provided laboratory timestamp, explicitly
identified in metadata, so this bench test does not depend on GNSS reception.

The test checks exact sample counts, roughly 60 seconds of real capture time,
continuous DMA/PCM delivery and absence of post-preroll saturation. It closes and
reads back each SD file and exports it through RTT with offsets and checksums.
`scripts/verify_rpc_audio.py` reconstructs the files, validates STREAMINFO, strictly
decodes all audio with FFmpeg, and compares every decoded PCM sample's rolling
checksum with an independent AudioSource reader. Actual rates, sample counts,
file hashes and measured levels are saved in a machine-readable report. A
calibrated acoustic stimulus remains necessary for microphone SNR/THD qualification.

Run `scripts/test_rpc_audio.ps1`, then run the verifier against the printed
session's `target.log`. The test creates new audio files and preserves existing
card contents; names that already exist are rejected rather than overwritten.

# Testing

Make a small testsuite under:
servicetests/audiorecorder

This by necessity will require other services to correctly operate e.g. the storage service and the time service. 

It needs to wait until the GPS time is valid before starting.

This should save minute long, mono, 16kHz audio wav files to sd card with 10 minute long directory.


# Prototype wav header:

To help guide your implementation, a previous wave header has been written here (https://raw.githubusercontent.com/acmarkham/CARACAL_EVO_COMBRETUM/refs/heads/main/EvoC_007_Mpala/wavheader.h). This makes a 512 byte chunk for the wav header, sets it to an arbitrary length (which means that we don't need to come back to the header once the file is complete to update it again) and leaves most of the chunk for a COMMENT field. The index of the COMMENT field is then passed up to be filled with whatever human readable string meta data is necessary. You should use this as a rough model for making your own wavheader.

```
#ifndef __WavHeader_h
#define __WavHeader_h

#include "mbed.h"
// NB: Length of comment must be even or padding fails in the wavheader
// We make a big field here (448) so that the header is exactly one block size (512 bytes)
#define LENGTH_OF_COMMENT 448

//
// Header for wav files with 32-bit integer samples
// borrowed with modification from
// https://gist.github.com/stoneface86/747da307f723d89fbf118d0bc8db2da3
// and this has details of info (metadata)
// https://www.recordingblogs.com/wiki/list-chunk-of-a-wave-file
// __attribute__((packed))
#pragma push
#pragma pack(1)

typedef struct chunkID{
    char ID[4];
}chunkID_t;

typedef struct chunkHeader{
    chunkID_t chunkID;
    uint32_t chunkSize;
}chunkHeader_t;

typedef struct wavFormat{
    uint16_t fmtTag;            // = 0x1 for PCM_INT
    uint16_t fmtChannels;       // [B]
    uint32_t fmtSampleRate;     // [B]
    uint32_t fmtAvgBytesPerSec; // [B] = 4 * fmtSampleRate * fmtChannels
    uint16_t fmtBlockAlign;     // [B] = 4 * fmtChannels
    uint16_t fmtBitsPerSample;  // = 32
}wavFormat_t;

typedef struct comment{
    chunkHeader_t commentHeader;
    char comment[LENGTH_OF_COMMENT];
}comment_t;

struct wavHeader{
    chunkHeader_t riff; //'RIFF'
    chunkID_t format;   // 'WAVE'
    chunkHeader_t fmtHeader; // 'fmt '
    wavFormat_t wavFormat;
    chunkHeader_t list; // 'LIST'
    chunkID_t info;     // 'INFO' (subchunk of LIST)
    comment_t comment;
    chunkHeader_t data; // 'DATA'

    // default constructor
    wavHeader()
    {
        // ----------------------------
        //  RIFF header 'RIFF'
        riff.chunkID.ID[0] = 'R';
        riff.chunkID.ID[1] = 'I';
        riff.chunkID.ID[2] = 'F';
        riff.chunkID.ID[3] = 'F';
        // size
        riff.chunkSize = sizeof(wavHeader);
        // WAVE header
        format.ID[0] = 'W';
        format.ID[1] = 'A';
        format.ID[2] = 'V';
        format.ID[3] = 'E';
        // ----------------------------
        // Format header
        fmtHeader.chunkID.ID[0] = 'f';
        fmtHeader.chunkID.ID[1] = 'm';
        fmtHeader.chunkID.ID[2] = 't';
        fmtHeader.chunkID.ID[3] = ' ';
        fmtHeader.chunkSize = sizeof(wavFormat_t);
        wavFormat.fmtTag = 0x01;            // PCM
        wavFormat.fmtChannels = 0x01;       // 1 channel
        wavFormat.fmtSampleRate = 44100;    // 44.1 kHz
        wavFormat.fmtAvgBytesPerSec = 44100*4*1; // 44.1kHz * 4 bytes * 1 channel
        wavFormat.fmtBlockAlign = 4;        // Align to the word (4 bytes)
        wavFormat.fmtBitsPerSample =32;     // 32 bits per sample
        // -----------------------------
        // LIST
        list.chunkID.ID[0] = 'L';
        list.chunkID.ID[1] = 'I';
        list.chunkID.ID[2] = 'S';
        list.chunkID.ID[3] = 'T';
        list.chunkSize = sizeof(info) + sizeof(comment);
        // INFO
        info.ID[0] = 'I';
        info.ID[1] = 'N';
        info.ID[2] = 'F';
        info.ID[3] = 'O';
        // Comment (ICMT)
        comment.commentHeader.chunkID.ID[0] = 'I';
        comment.commentHeader.chunkID.ID[1] = 'C';
        comment.commentHeader.chunkID.ID[2] = 'M';
        comment.commentHeader.chunkID.ID[3] = 'T';
        comment.commentHeader.chunkSize = LENGTH_OF_COMMENT;
        comment.comment[0] = 'A';
        comment.comment[1] = 'b';
        comment.comment[2] = '#'; 
        comment.comment[3] = 0; 
        // ---------------------------
        // data field
        data.chunkID.ID[0] = 'd';
        data.chunkID.ID[1] = 'a';
        data.chunkID.ID[2] = 't';
        data.chunkID.ID[3] = 'a';
        // Todo - this should be set *properly* by the main function
        // also, perhaps setting it slightly larger than anticipated would be sensible
        data.chunkSize = 44100*4*105;
    }
};
#pragma pop

#endif
```
