//! Shared conversion from timed hardware packets into a continuous PCM timeline.
use raylar_audiosource::AudioSource;

#[derive(Default)]
pub struct Timeline {
    origin: Option<(u64, u64)>,
    frames: u64,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    InvalidPacket,
    BackwardClock,
    Overflow,
    Source(raylar_audiosource::Error),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Publication {
    pub first_frame: u64,
    pub missing_frames: u64,
    pub frames: usize,
}
impl Timeline {
    pub const fn new() -> Self {
        Self {
            origin: None,
            frames: 0,
        }
    }
    pub fn frames(&self) -> u64 {
        self.frames
    }
    pub fn reset(&mut self) {
        self.origin = None;
    }
    pub fn publish<const C: usize, const R: usize>(
        &mut self,
        source: &AudioSource<C, R>,
        samples: usize,
        ticks: u64,
        sample: impl FnMut(usize) -> i32,
    ) -> Result<Publication, Error> {
        let format = source.format();
        let channels = usize::from(format.channels);
        if channels == 0
            || format.sample_rate_hz == 0
            || format.timestamp_hz == 0
            || samples == 0
            || !samples.is_multiple_of(channels)
        {
            return Err(Error::InvalidPacket);
        }
        let (origin, origin_frame) = *self.origin.get_or_insert((ticks, self.frames));
        let delta = ticks.checked_sub(origin).ok_or(Error::BackwardClock)?;
        let rate = u64::from(format.sample_rate_hz);
        let hz = u64::from(format.timestamp_hz);
        let first = origin_frame
            .checked_add(
                delta
                    .checked_mul(rate)
                    .and_then(|n| n.checked_add(hz / 2))
                    .ok_or(Error::Overflow)?
                    / hz,
            )
            .ok_or(Error::Overflow)?;
        let missing = first.checked_sub(self.frames).ok_or(Error::BackwardClock)?;
        if missing != 0 {
            if !crate::settings::FILL_AUDIO_GAPS {
                return Err(Error::InvalidPacket);
            }
            let count = missing
                .checked_mul(channels as u64)
                .and_then(|n| usize::try_from(n).ok())
                .ok_or(Error::Overflow)?;
            source
                .write_from_fn(
                    count,
                    origin + (self.frames - origin_frame) * hz / rate,
                    |_| 0,
                )
                .map_err(Error::Source)?;
        }
        source
            .write_from_fn(samples, ticks, sample)
            .map_err(Error::Source)?;
        self.frames = first + (samples / channels) as u64;
        Ok(Publication {
            first_frame: first,
            missing_frames: missing,
            frames: samples / channels,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use raylar_audiosource::{AudioFormat, ReaderStart};
    #[test]
    fn both_boards_preserve_measured_gap_and_retained_audio() {
        for n in [4, 6] {
            let source = AudioSource::<96, 1>::new(AudioFormat::new(16000, n, 1000000));
            let mut reader = source.register(ReaderStart::Latest).unwrap();
            let mut timeline = Timeline::new();
            timeline
                .publish(&source, 4 * n as usize, 1000000, |_| 123)
                .unwrap();
            reader
                .read(4 * n as usize, |c| {
                    assert!(c.first.iter().all(|&v| v == 123));
                    c.len()
                })
                .unwrap();
            let p = timeline.publish(&source, 4 * n as usize, 1000500, |_| 456);
            if crate::settings::FILL_AUDIO_GAPS {
                assert_eq!(p.unwrap().missing_frames, 4);
                reader
                    .read(8 * n as usize, |c| {
                        let mut data = c.first.iter().chain(c.second);
                        assert!(data.by_ref().take(4 * n as usize).all(|&v| v == 0));
                        assert!(data.all(|&v| v == 456));
                        c.len()
                    })
                    .unwrap();
                assert_eq!(timeline.frames(), 12);
                assert_eq!(source.timestamp_error_ticks(), 0);
            } else {
                assert_eq!(p, Err(Error::InvalidPacket));
            }
        }
    }
    #[test]
    fn backward_epoch_is_not_silently_retimed() {
        let source = AudioSource::<16, 1>::new(AudioFormat::new(16000, 4, 1000000));
        let mut t = Timeline::new();
        t.publish(&source, 16, 1000000, |_| 1).unwrap();
        assert_eq!(
            t.publish(&source, 16, 999999, |_| 1),
            Err(Error::BackwardClock)
        );
        source.report_discontinuity(0);
        t.reset();
        assert_eq!(
            t.publish(&source, 16, 2000000, |_| 2).unwrap().first_frame,
            4
        );
        assert_eq!(t.frames(), 8);
    }
}
