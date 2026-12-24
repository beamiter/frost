//! One latch per stream shared by its terminal and rendered snapshots.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

#[derive(Debug, Default)]
pub(crate) struct StreamPreroll {
    first_poll: OnceLock<Instant>,
    drawn: AtomicBool,
}

impl StreamPreroll {
    /// The first poll claims the decoder and obtains its transparent placeholder.
    /// Another update can arrive before Iced has even compiled the video shader.
    /// Keep that handle until a renderer draws it, without starting the clock.
    pub(crate) fn waiting(&self, now: Instant) -> bool {
        if self.drawn.load(Ordering::Relaxed) {
            return false;
        }
        let Some(start) = self.first_poll.get() else {
            let _ = self.first_poll.set(now);
            return false;
        };
        // A discarded surface or a lost draw callback must not block forever.
        now.saturating_duration_since(*start) < Duration::from_secs(45)
    }

    pub(crate) fn drawn(&self) {
        self.drawn.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn prefetch_once_then_wait_for_this_stream_to_draw() {
        let stream = Arc::new(StreamPreroll::default());
        let other = StreamPreroll::default();
        let now = Instant::now();
        assert!(!stream.waiting(now));
        assert!(stream.waiting(now));
        other.drawn();
        assert!(stream.waiting(now + Duration::from_millis(15)));
        let snapshot = Arc::clone(&stream);
        snapshot.drawn();
        assert!(!stream.waiting(now + Duration::from_millis(16)));
        assert!(!stream.waiting(now + Duration::from_millis(17)));
    }

    #[test]
    fn failed_first_draw_does_not_hold_playback_forever() {
        let stream = StreamPreroll::default();
        let now = Instant::now();
        assert!(!stream.waiting(now));
        assert!(stream.waiting(now + Duration::from_millis(44_999)));
        assert!(!stream.waiting(now + Duration::from_secs(45)));
    }
}
