# Static RPC service

Implements [Service RPC ADR](../../../SpecAndDesign/ADR/services/rpc/Service%20RPC.md).
The service is `no_std`, synchronous and allocation-free. It has no worker task,
startup ordering, mutable registration, or transport dependencies.

The global firmware registry is composed in
[`aardwolf_common::rpc`](../../../apps/aardwolf_common/rpc.rs) and shared by U5
and L4. `registry()` returns a view of compile-time tables, with lifetimes that
allow invocation contexts to borrow live services. Its inline const block
validates registration at compile time; it does not build tables at runtime.
Duplicate command names, including collisions across services, fail compilation.
An application can compose a different registry using the same service tables.

## Calling commands

```rust,ignore
use aardwolf_common::rpc::{invoke, Context};
use raylar_audio_recorder_service::rpc::RecordingFormat;
use raylar_rpc_service::{RpcType, Value};

let mut context = Context {
    audio: Some(&mut audio_control),
    recording: Some(&mut recorder),
};
invoke("audio.set_enabled", &[Value::Bool(true)], &mut context)?;
invoke("recording.set_format", &[RecordingFormat::Flac.into_value()], &mut context)?;
```

Contexts supply optional, exclusively borrowed service controls. Missing controls
return `ServiceUnavailable`; services can also report that they are busy or not
ready. The caller owns service access and concurrency coordination. Calls run in
the caller's task context; do not invoke blocking or task-only hardware operations
from interrupts. Handler success means the synchronous service operation completed.

| Command | Argument | Return |
| --- | --- | --- |
| `audio.set_enabled` | `Bool` | `Unit` |
| `audio.set_sampling_rate` | `U32`, Hz: 2000, 4000, 8000, 16000, 32000, 48000, 96000 | `Unit` |
| `audio.set_channel_count` | `U8`: 1, 4, 6 | `Unit` |
| `recording.set_format` | `Enum("recording.Format")`: WAV = 0, FLAC = 1 | `Unit` |

Names are exact and case-sensitive. Wrong counts and types are rejected before
dispatch; integers are not coerced. Unknown enum discriminants and invalid audio
values are rejected before entering the backend. Service errors distinguish
unavailable, invalid/unsupported values, and execution failures. Failure codes are
service-owned `u32` values preserved alongside the service name.

`Stm32AudioControl` supports stopped U5 sampling-rate changes using quality-first
SINC5/reshape profiles and filtered software decimation. Capture must acknowledge
a stop and all AudioSource readers must be dropped before changing rate. The
caller restarts capture and constructs a recorder with the new format; see the
[Audio ADR](../../../SpecAndDesign/ADR/services/audio/Service%20Audio.md) for the
profiles and lifecycle. The seven-rate FLAC test is `rpc-audio-rates`, run with
`scripts/test_rpc_audio.ps1` and checked by `scripts/verify_rpc_audio.py`.

`FixedFormatAudio` remains available for immutable PCM capture pipelines. Enable
changes use an application callback, which must apply its capture and power
policy. Current rate/channel values succeed; changes return `UnsupportedValue`.
This adapter intentionally rejects live rate or channel changes. The configurable
adapter coordinates a new capture epoch instead of changing a live recorder's
PCM rate independently of its metadata.

`AudioRecorder` implements `RecordingControl`. A stopped mono recorder can switch
between WAV and FLAC if its buffers can support the target codec. FLAC settings
are preserved across switches; a WAV-created recorder chooses a fitting FLAC
block size (2048, 1024, 512 or 256) and otherwise uses the encoder defaults.
Multichannel FLAC, insufficient buffers and incompatible WAV capacity return
`UnsupportedValue`. Started sessions, including pending FLAC headers, reject
changes with `ServiceUnavailable`. A rejected change leaves the current container
intact. Hexaphonic CRCL sessions are outside this WAV/FLAC control interface.

## Declaring commands

Each service owns its `rpc::Commands<C>::COMMANDS` table and its context trait.
The application lists service tables once; adding commands to a service does not
require editing a central dispatcher. `rpc_command!` derives argument/return
metadata and conversion from a Rust signature and type-checks its handler:

```rust,ignore
rpc_command!("audio.set_enabled", "audio", C, set_enabled, (enabled: bool) -> ())
```

Scalar types are `()`, `bool`, `u8`, `u32`, `i32` and `u64`. Services can implement
`RpcType` for enums, using a stable type identifier and validated discriminants.
The dispatcher already handles typed return values and verifies their declared
type; no production getter commands are introduced. A raw `Command::new` is also
available for adapters. Keep handlers bounded and nonblocking.

Configuration parsing, persistence, scheduling, transport and remote access
policy belong to future callers and are not implemented here.

## Validation

```powershell
rtk cargo test -p raylar-rpc-service -p raylar-audio-recorder-service -p aardwolf-common --lib --target x86_64-pc-windows-msvc --locked --offline
rtk cargo test -p raylar-rpc-service --doc --target x86_64-pc-windows-msvc --locked --offline
rtk cargo test -p aardwolf-common --lib --features profile-l4 --target x86_64-pc-windows-msvc --locked --offline
rtk proxy powershell -ExecutionPolicy Bypass -File scripts/firmware.ps1 service-test-rpc -MonitorSeconds 20 -Until 'RPC TARGET PASS' -Offline
```

The U5 smoke test exercises the shared registry, real fixed-format audio adapter,
and a recording control fixture. Its allocator panics if used, checking that RPC
needs no heap. Host recorder tests cover real WAV/FLAC file headers, sample counts,
configuration preservation, busy sessions and unsupported transitions. A rustdoc
compile-fail test checks duplicate registration rejection.
