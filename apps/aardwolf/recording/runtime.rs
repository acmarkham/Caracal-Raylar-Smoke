//! Rebuild stopped codecs/readers while retaining the same bounded workspaces.
use super::*;
use raylar_audio_recorder_service::{
    AudioRecorder, BorrowedBuffers, HexaphonicBuffers, HexaphonicConfig, ReferenceFormat,
};
use raylar_audiosource::{AudioFormat, AudioSource};

type Mono<'a, S, M, const C: usize, const R: usize, const E: usize, const P: usize> =
    AudioRecorder<'a, S, M, C, R, E, P, BorrowedBuffers<'a, E, P>>;

enum Inner<
    'a,
    S: RecordingStorage,
    M,
    const C: usize,
    const R: usize,
    const E: usize,
    const P: usize,
> {
    Mono(Mono<'a, S, M, C, R, E, P>, &'a mut [i32], &'a mut [u8]),
    Quad(Session<'a, S, M, C, R, 4>),
    Hex(Session<'a, S, M, C, R, 6>),
}

pub struct RuntimeRecorder<
    'a,
    S: RecordingStorage,
    M,
    const C: usize,
    const R: usize,
    const E: usize,
    const P: usize,
> {
    source: &'a AudioSource<C, R>,
    inner: Option<Inner<'a, S, M, C, R, E, P>>,
    mono_gaps: GapTracker,
    mono_report: Option<Gap>,
}

// All variants deliberately share one lifecycle and one storage owner.
macro_rules! dispatch {
    ($self:ident, $r:ident, $body:expr) => {
        match $self.inner.as_mut().expect("recorder constructed") {
            Inner::Mono($r, ..) => $body,
            Inner::Quad($r) => $body,
            Inner::Hex($r) => $body,
        }
    };
}

impl<
        'a,
        S: RecordingStorage,
        M: MetadataSource,
        const C: usize,
        const R: usize,
        const E: usize,
        const P: usize,
    > RuntimeRecorder<'a, S, M, C, R, E, P>
{
    pub fn new(
        source: &'a AudioSource<C, R>,
        storage: S,
        metadata: M,
        config: HexaphonicConfig,
        buffers: HexaphonicBuffers<'a>,
    ) -> Result<Self, AudioRecorderError<S::Error>> {
        Ok(Self {
            source,
            inner: Some(Self::build(source, storage, metadata, config, buffers)?),
            mono_gaps: GapTracker::default(),
            mono_report: None,
        })
    }

    fn build(
        source: &'a AudioSource<C, R>,
        storage: S,
        metadata: M,
        config: HexaphonicConfig,
        buffers: HexaphonicBuffers<'a>,
    ) -> Result<Inner<'a, S, M, C, R, E, P>, AudioRecorderError<S::Error>> {
        match source.format().channels {
            1 => {
                let ReferenceFormat::Flac(flac) = config.reference else {
                    return Err(AudioRecorderError::InvalidConfig);
                };
                let encoded = buffers
                    .reference_output
                    .try_into()
                    .map_err(|_| AudioRecorderError::InvalidConfig)?;
                let pcm = buffers
                    .reference_pcm
                    .try_into()
                    .map_err(|_| AudioRecorderError::InvalidConfig)?;
                let mut recorder = AudioRecorder::<'a, S, M, C, R, E, P>::new_flac_with_buffers(
                    source,
                    storage,
                    metadata,
                    config.recorder,
                    flac,
                    encoded,
                    pcm,
                )?;
                recorder.set_silence_on_overrun(crate::settings::FILL_AUDIO_GAPS)?;
                Ok(Inner::Mono(recorder, buffers.pcm, buffers.spatial_output))
            }
            4 => Ok(Inner::Quad(Session::new(ChannelRecorder::new(
                source, storage, metadata, config, buffers,
            )?)?)),
            6 => Ok(Inner::Hex(Session::new(ChannelRecorder::new(
                source, storage, metadata, config, buffers,
            )?)?)),
            _ => Err(AudioRecorderError::InvalidConfig),
        }
    }

    /// The producer must have acknowledged stop and `stop` must have completed.
    /// Dropping the old reader before changing AudioSource prevents a file from
    /// observing PCM with a format different from its headers.
    // Rebuilding the runtime enum needs large temporary variants. Keeping this
    // rare transition out of the caller prevents its stack reservation from
    // remaining live throughout normal recording and filesystem rollover.
    #[inline(never)]
    pub fn reconfigure_stopped(
        &mut self,
        format: AudioFormat,
        config: HexaphonicConfig,
    ) -> Result<(), AudioRecorderError<S::Error>> {
        let (storage, metadata, buffers) = match self.inner.take().expect("recorder constructed") {
            Inner::Mono(r, pcm, spatial_output) => {
                let (storage, metadata, borrowed) = r.into_stopped_parts();
                let (reference_output, reference_pcm) = borrowed.into_parts();
                (
                    storage,
                    metadata,
                    HexaphonicBuffers {
                        pcm,
                        spatial_output,
                        reference_pcm,
                        reference_output,
                    },
                )
            }
            Inner::Quad(r) => r.into_stopped_parts(),
            Inner::Hex(r) => r.into_stopped_parts(),
        };
        self.source
            .reconfigure_stopped(format)
            .map_err(AudioRecorderError::AudioSource)?;
        self.inner = Some(Self::build(
            self.source,
            storage,
            metadata,
            config,
            buffers,
        )?);
        Ok(())
    }

    pub async fn start_at(
        &mut self,
        utc: UtcTimestamp,
    ) -> Result<(), AudioRecorderError<S::Error>> {
        self.mono_gaps = GapTracker::default();
        self.mono_report = None;
        dispatch!(self, r, r.start_at(utc).await)
    }
    pub async fn stop(&mut self) -> Result<(), AudioRecorderError<S::Error>> {
        dispatch!(self, r, r.stop().await)
    }
    pub async fn record_next_with_source_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<RecorderProgress, AudioRecorderError<S::Error>> {
        match self.inner.as_mut().expect("recorder constructed") {
            Inner::Mono(r, ..) => {
                let progress = r.record_next_with_source_timeout(timeout).await?;
                let frames = progress.dropped_samples;
                READER_SILENCE_FRAMES.fetch_add(frames.min(u32::MAX as u64) as u32, Relaxed);
                let first = r
                    .next_source_frame()
                    .unwrap_or(0)
                    .saturating_sub(progress.pcm_samples as u64);
                self.mono_report = self.mono_gaps.observe(first, frames, progress.rotated);
                Ok(progress)
            }
            Inner::Quad(r) => r.record_next_with_source_timeout(timeout).await,
            Inner::Hex(r) => r.record_next_with_source_timeout(timeout).await,
        }
    }
    pub fn storage(&self) -> &S {
        match self.inner.as_ref().expect("recorder constructed") {
            Inner::Mono(r, ..) => r.storage(),
            Inner::Quad(r) => r.storage(),
            Inner::Hex(r) => r.storage(),
        }
    }
    pub fn storage_mut(&mut self) -> &mut S {
        dispatch!(self, r, r.storage_mut())
    }
    pub fn take_gap(&mut self) -> Option<Gap> {
        match self.inner.as_mut().expect("recorder constructed") {
            Inner::Mono(..) => self.mono_report.take(),
            Inner::Quad(r) => r.take_gap(),
            Inner::Hex(r) => r.take_gap(),
        }
    }
    pub fn take_lifecycle_metrics(&mut self) -> LifecycleMetrics {
        match self.inner.as_mut().expect("recorder constructed") {
            Inner::Mono(..) => LifecycleMetrics::default(),
            Inner::Quad(r) => r.take_lifecycle_metrics(),
            Inner::Hex(r) => r.take_lifecycle_metrics(),
        }
    }
}
