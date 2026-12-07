//! Application-owned paired session policy and gap diagnostics for both boards.
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use embassy_time::Duration;
use raylar_audio_recorder_service::{
    AudioRecorderError, ChannelRecorder, LifecycleMetrics, MetadataSource, RecorderProgress,
    RecordingStorage,
};
use raylar_time_service::UtcTimestamp;
mod runtime;
pub use runtime::RuntimeRecorder;

pub static READER_SILENCE_FRAMES: AtomicU32 = AtomicU32::new(0);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gap {
    pub first_source_frame: u64,
    pub frames: u64,
}
impl core::fmt::Display for Gap {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "reason=retention first_source_frame={} frames={} fill=zero_all_channels",
            self.first_source_frame, self.frames
        )
    }
}
#[derive(Default)]
struct GapTracker {
    pending: Option<Gap>,
}
impl GapTracker {
    fn observe(&mut self, first: u64, frames: u64, boundary: bool) -> Option<Gap> {
        if frames != 0 {
            match &mut self.pending {
                Some(gap) => gap.frames += frames,
                None => {
                    self.pending = Some(Gap {
                        first_source_frame: first,
                        frames,
                    })
                }
            }
        }
        if frames == 0 || boundary {
            self.pending.take()
        } else {
            None
        }
    }
}
pub struct Session<'a, S: RecordingStorage, M, const C: usize, const R: usize, const N: usize> {
    recorder: ChannelRecorder<'a, S, M, C, R, N>,
    gaps: GapTracker,
    report: Option<Gap>,
}
impl<
        'a,
        S: RecordingStorage,
        M: MetadataSource,
        const C: usize,
        const R: usize,
        const N: usize,
    > Session<'a, S, M, C, R, N>
{
    pub fn new(
        mut recorder: ChannelRecorder<'a, S, M, C, R, N>,
    ) -> Result<Self, AudioRecorderError<S::Error>> {
        recorder.set_silence_on_overrun(crate::settings::FILL_AUDIO_GAPS)?;
        Ok(Self {
            recorder,
            gaps: GapTracker::default(),
            report: None,
        })
    }
    pub async fn start_at(
        &mut self,
        utc: UtcTimestamp,
    ) -> Result<(), AudioRecorderError<S::Error>> {
        self.gaps = GapTracker::default();
        self.report = None;
        self.recorder.start_at(utc).await
    }
    pub async fn record_next_with_source_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<RecorderProgress, AudioRecorderError<S::Error>> {
        let progress = self
            .recorder
            .record_next_with_source_timeout(timeout)
            .await?;
        let frames = progress.dropped_samples / N as u64;
        READER_SILENCE_FRAMES.fetch_add(frames.min(u32::MAX as u64) as u32, Relaxed);
        let first = self
            .recorder
            .next_source_frame()
            .unwrap_or(0)
            .saturating_sub((progress.pcm_samples / N) as u64);
        self.report = self.gaps.observe(first, frames, progress.rotated);
        Ok(progress)
    }
    pub fn take_gap(&mut self) -> Option<Gap> {
        self.report.take()
    }
    pub fn storage(&self) -> &S {
        self.recorder.storage()
    }
    pub fn storage_mut(&mut self) -> &mut S {
        self.recorder.storage_mut()
    }
    pub fn take_lifecycle_metrics(&mut self) -> LifecycleMetrics {
        self.recorder.take_lifecycle_metrics()
    }
    pub async fn stop(&mut self) -> Result<(), AudioRecorderError<S::Error>> {
        self.recorder.stop().await
    }

    pub fn into_stopped_parts(
        self,
    ) -> (S, M, raylar_audio_recorder_service::HexaphonicBuffers<'a>) {
        self.recorder.into_stopped_parts()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gap_reporting_splits_only_at_rotation_or_real_audio() {
        let mut g = GapTracker::default();
        assert_eq!(g.observe(950, 25, false), None);
        assert_eq!(
            g.observe(975, 25, true),
            Some(Gap {
                first_source_frame: 950,
                frames: 50
            })
        );
        assert_eq!(g.observe(1000, 25, false), None);
        assert_eq!(
            g.observe(1025, 0, false),
            Some(Gap {
                first_source_frame: 1000,
                frames: 25
            })
        );
    }
}
