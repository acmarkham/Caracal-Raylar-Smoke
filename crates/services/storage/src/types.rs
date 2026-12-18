use aligned::{Aligned, A4};
use raylar_drivers::storage::FileHandle;

pub(crate) const PATH_CAPACITY: usize = 128;

#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    Log,
    Audio,
    GpsTiming,
}

#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageLayout {
    Flat,
    DailyFolders,
    HourlyFolders,
    MissionFolders,
    IntervalFolders { interval_seconds: i64 },
}

impl StorageLayout {
    pub(crate) const fn is_valid(self) -> bool {
        match self {
            Self::IntervalFolders { interval_seconds } => interval_seconds > 0,
            _ => true,
        }
    }
}

#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamHandle {
    index: u8,
    generation: u8,
}

impl StreamHandle {
    pub(crate) const fn new(index: usize, generation: u8) -> Self {
        Self {
            index: index as u8,
            generation,
        }
    }

    pub(crate) const fn index(self) -> usize {
        self.index as usize
    }

    pub(crate) const fn generation(self) -> u8 {
        self.generation
    }
}

#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Debug, PartialEq, Eq)]
pub enum StorageServiceError<E> {
    Backend(E),
    InvalidConfig,
    InvalidStream,
    TooManyStreams,
    OutOfSpace,
    InvalidTimestamp,
    InvalidPath,
}

pub(crate) struct StreamSlot<const WRITE_BUFFER_BYTES: usize> {
    pub audio: bool,
    pub last_checkpoint_second: Option<i64>,
    pub generation: u8,
    pub file: Option<FileHandle>,
    pub pending: Aligned<A4, [u8; WRITE_BUFFER_BYTES]>,
    pub pending_len: usize,
}

impl<const WRITE_BUFFER_BYTES: usize> StreamSlot<WRITE_BUFFER_BYTES> {
    /// UTC can be unavailable at startup or corrected backwards by GPS.
    pub fn audio_checkpoint_due(&mut self, now: Option<i64>, interval: i64) -> bool {
        if !self.audio {
            return false;
        }
        let Some(now) = now else { return false };
        match self.last_checkpoint_second {
            Some(last) if now.saturating_sub(last) >= interval => true,
            Some(last) if now >= last => false,
            _ => {
                self.last_checkpoint_second = Some(now);
                false
            }
        }
    }

    pub fn new(generation: u8) -> Self {
        Self {
            audio: false,
            last_checkpoint_second: None,
            generation,
            file: None,
            pending: Aligned([0; WRITE_BUFFER_BYTES]),
            pending_len: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_checkpoint_interval_and_retry() {
        let mut slot = StreamSlot::<512>::new(1);
        slot.audio = true;
        slot.last_checkpoint_second = Some(100);
        assert!(!slot.audio_checkpoint_due(Some(109), 10));
        assert!(slot.audio_checkpoint_due(Some(110), 10));
        // A failed flush must remain due until its caller records success.
        assert!(slot.audio_checkpoint_due(Some(111), 10));
        slot.last_checkpoint_second = Some(111);
        assert!(!slot.audio_checkpoint_due(Some(120), 10));
        assert!(slot.audio_checkpoint_due(Some(121), 10));
    }

    #[test]
    fn audio_checkpoint_recovers_missing_and_backwards_utc() {
        let mut slot = StreamSlot::<512>::new(1);
        slot.audio = true;
        assert!(!slot.audio_checkpoint_due(None, 10));
        assert!(!slot.audio_checkpoint_due(Some(100), 10));
        assert!(!slot.audio_checkpoint_due(Some(90), 10));
        assert!(!slot.audio_checkpoint_due(None, 10));
        assert!(slot.audio_checkpoint_due(Some(100), 10));
    }

    #[test]
    fn logs_retain_their_own_checkpoint_policy() {
        let mut slot = StreamSlot::<512>::new(1);
        slot.last_checkpoint_second = Some(100);
        assert!(!slot.audio_checkpoint_due(Some(200), 10));
    }
}
