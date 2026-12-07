//! Coordinated SD shutdown. Owners acknowledge only after successful closes.
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

const RUNNING: u8 = 0;
const CLOSING: u8 = 1;
const READY: u8 = 2;

pub struct Removal {
    state: AtomicU8,
    audio_closed: AtomicBool,
}

impl Removal {
    pub const fn new() -> Self {
        Self {
            state: AtomicU8::new(RUNNING),
            audio_closed: AtomicBool::new(true),
        }
    }

    pub fn request(&self) -> bool {
        self.state
            .compare_exchange(RUNNING, CLOSING, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn requested(&self) -> bool {
        self.state.load(Ordering::Acquire) != RUNNING
    }

    /// Call before spawning a recorder, including an initially disabled one.
    pub fn audio_started(&self) {
        self.audio_closed.store(false, Ordering::Release);
    }

    pub fn audio_closed(&self) {
        self.audio_closed.store(true, Ordering::Release);
    }

    pub fn audio_is_closed(&self) -> bool {
        self.audio_closed.load(Ordering::Acquire)
    }

    /// The log owner calls this after audio acknowledgement and unmount.
    pub fn ready(&self) {
        assert!(self.requested() && self.audio_is_closed());
        self.state.store(READY, Ordering::Release);
    }

    pub fn is_ready(&self) -> bool {
        self.state.load(Ordering::Acquire) == READY
    }
}

pub static REMOVAL: Removal = Removal::new();

/// Consecutive 10 ms samples reject switch bounce in either direction.
#[derive(Default)]
pub struct Contact {
    count: u8,
}

impl Contact {
    pub fn stable(&mut self, asserted: bool) -> bool {
        self.count = if asserted {
            self.count.saturating_add(1)
        } else {
            0
        };
        self.count >= 6
    }
}

/// Starts at the ready indication, never times out while the card is absent.
pub struct ReadyWindow {
    since_ms: u64,
    removed: bool,
    absent: Contact,
    present: Contact,
}

impl ReadyWindow {
    pub fn new(now_ms: u64) -> Self {
        Self {
            since_ms: now_ms,
            removed: false,
            absent: Contact::default(),
            present: Contact::default(),
        }
    }

    pub fn restart(&mut self, now_ms: u64, absent: bool) -> bool {
        if self.absent.stable(absent) {
            self.removed = true;
        }
        let inserted = self.present.stable(!absent);
        inserted && (self.removed || now_ms.saturating_sub(self.since_ms) >= 60_000)
    }

    pub fn flash_on(&self, now_ms: u64) -> bool {
        (now_ms.saturating_sub(self.since_ms) / 250) % 2 == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_requires_the_shutdown_handshake() {
        let removal = Removal::new();
        removal.audio_started();
        assert!(removal.request());
        assert!(!removal.request());
        assert!(!removal.is_ready());
        assert!(!removal.audio_is_closed());
        removal.audio_closed();
        removal.ready();
        assert!(removal.is_ready());
    }

    #[test]
    #[should_panic]
    fn cannot_signal_ready_before_audio_closes() {
        let removal = Removal::new();
        removal.audio_started();
        removal.request();
        removal.ready();
    }

    #[test]
    fn untouched_card_restarts_after_one_minute_from_ready() {
        let mut window = ReadyWindow::new(12_000);
        for now in (12_000..72_000).step_by(10) {
            assert!(!window.restart(now, false));
        }
        assert!(window.restart(72_000, false));
    }

    #[test]
    fn removed_card_waits_indefinitely_then_debounces_reinsertion() {
        let mut window = ReadyWindow::new(0);
        for now in (0..120_000).step_by(10) {
            assert!(!window.restart(now, true));
        }
        for i in 0..5 {
            assert!(!window.restart(120_000 + i * 10, false));
        }
        assert!(window.restart(120_050, false));
    }

    #[test]
    fn bounce_is_not_a_card_swap_and_absent_at_timeout_never_restarts() {
        let mut window = ReadyWindow::new(0);
        for now in (0..60_000).step_by(10) {
            assert!(!window.restart(now, now % 20 == 0));
        }
        assert!(!window.restart(60_000, true));
        for now in (60_010..60_060).step_by(10) {
            assert!(!window.restart(now, false));
        }
        assert!(window.restart(60_060, false));
    }
}
