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
    /// Repeated polls can arrive before Iced has compiled the video shader.
    /// Preview the first decoded frame until a renderer draws it, keeping both
    /// the audio sink and the media clock paused throughout that interval.
    pub(crate) fn waiting(&self, now: Instant) -> bool {
        if self.drawn.load(Ordering::Relaxed) {
            return false;
        }
        let start = self.first_poll.get_or_init(|| now);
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
    fn preview_until_this_stream_draws_its_first_frame() {
        let stream = Arc::new(StreamPreroll::default());
        let other = StreamPreroll::default();
        let now = Instant::now();
        assert!(stream.waiting(now));
        assert!(stream.waiting(now + Duration::from_millis(1)));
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
        assert!(stream.waiting(now));
        assert!(stream.waiting(now + Duration::from_millis(44_999)));
        assert!(!stream.waiting(now + Duration::from_secs(45)));
    }
}
