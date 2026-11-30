#![no_std]
#![no_main]

use aardwolf_common::rpc::{invoke, registry, Context};
use embassy_executor::Spawner;
use embassy_time::Timer;
use raylar_audio_recorder_service::rpc::{RecordingControl, RecordingFormat};
use raylar_audio_service::FixedFormatAudio;
use raylar_audiosource::AudioFormat;
use raylar_rpc_service::{ControlError, ControlResult, Error, RpcType, Value};
use {defmt_rtt as _, panic_probe as _};

// Some linked service dependencies use alloc elsewhere. Fail immediately if
// this synchronous RPC smoke test itself tries to allocate.
struct NoHeap;
unsafe impl core::alloc::GlobalAlloc for NoHeap {
    unsafe fn alloc(&self, _: core::alloc::Layout) -> *mut u8 {
        panic!("RPC allocated")
    }
    unsafe fn dealloc(&self, _: *mut u8, _: core::alloc::Layout) {
        panic!("RPC deallocated")
    }
}
#[global_allocator]
static ALLOCATOR: NoHeap = NoHeap;

struct Recording {
    format: RecordingFormat,
    ready: bool,
}
impl RecordingControl for Recording {
    fn set_format(&mut self, format: RecordingFormat) -> ControlResult {
        if !self.ready {
            return Err(ControlError::Unavailable);
        }
        self.format = format;
        Ok(())
    }
}

#[embassy_executor::main]
async fn main(_spawner: Spawner) -> ! {
    let _peripherals = embassy_stm32::init(Default::default());
    defmt::info!("RPC TARGET START");
    let mut enabled = false;
    let mut recording = Recording {
        format: RecordingFormat::Wav,
        ready: true,
    };
    assert_eq!(registry().commands().count(), 4);
    {
        let mut audio = FixedFormatAudio::new(AudioFormat::new(16_000, 1, 1_000_000), |value| {
            enabled = value;
            Ok(())
        });
        let mut context = Context {
            audio: Some(&mut audio),
            recording: Some(&mut recording),
        };
        assert!(invoke("audio.set_enabled", &[Value::Bool(true)], &mut context).is_ok());
        assert!(invoke(
            "audio.set_sampling_rate",
            &[Value::U32(16_000)],
            &mut context
        )
        .is_ok());
        assert!(invoke("audio.set_channel_count", &[Value::U8(1)], &mut context).is_ok());
        assert!(invoke(
            "recording.set_format",
            &[RecordingFormat::Flac.into_value()],
            &mut context
        )
        .is_ok());
        assert!(matches!(
            invoke("missing", &[], &mut context),
            Err(Error::UnknownCommand)
        ));
        assert!(matches!(
            invoke("audio.set_enabled", &[], &mut context),
            Err(Error::InvalidArgumentCount { .. })
        ));
        assert!(matches!(
            invoke("audio.set_enabled", &[Value::U8(1)], &mut context),
            Err(Error::InvalidArgumentType { .. })
        ));
        assert!(matches!(
            invoke("audio.set_sampling_rate", &[Value::U32(123)], &mut context),
            Err(Error::InvalidArgumentValue { .. })
        ));
        assert!(matches!(
            invoke("audio.set_channel_count", &[Value::U8(6)], &mut context),
            Err(Error::UnsupportedValue { .. })
        ));
        assert!(matches!(
            invoke(
                "recording.set_format",
                &[Value::Enum {
                    kind: "recording.Format",
                    value: 99
                }],
                &mut context
            ),
            Err(Error::InvalidArgumentValue { .. })
        ));
    }
    assert!(enabled);
    assert_eq!(recording.format, RecordingFormat::Flac);
    recording.ready = false;
    assert!(matches!(
        invoke(
            "recording.set_format",
            &[RecordingFormat::Wav.into_value()],
            &mut Context {
                audio: None,
                recording: Some(&mut recording)
            }
        ),
        Err(Error::ServiceUnavailable { .. })
    ));
    assert!(matches!(
        invoke(
            "audio.set_enabled",
            &[Value::Bool(false)],
            &mut Context::default()
        ),
        Err(Error::ServiceUnavailable { .. })
    ));
    defmt::info!("RPC TARGET PASS commands=4");
    loop {
        Timer::after_secs(5).await;
    }
}
