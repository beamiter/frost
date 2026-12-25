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
        if !self.needs_ack() {
            return false;
        }
        let start = self.first_poll.get_or_init(|| now);
        // A discarded surface or a lost draw callback must not block forever.
        now.saturating_duration_since(*start) < Duration::from_secs(45)
    }

    pub(crate) fn needs_ack(&self) -> bool {
        !self.drawn.load(Ordering::Relaxed)
    }

    /// A decoder returning an empty preview has no visible pixels or PTS yet.
    /// Poll at most once per display interval. Keep an earlier pending wake so
    /// that incoming PTY chunks cannot push the first picture into the future.
    pub(crate) fn preview_deadline(
        now: Instant,
        pending: Option<Instant>,
        next_in: Option<Duration>,
    ) -> Option<Instant> {
        let due = now.checked_add(next_in?.max(Duration::from_millis(16)))?;
        Some(pending.filter(|&t| t > now && t < due).unwrap_or(due))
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

    #[test]
    fn preview_wakes_are_bounded_and_do_not_slide_with_pty_updates() {
        let now = Instant::now();
        let poll = Some(Duration::from_millis(6));
        let due = StreamPreroll::preview_deadline(now, None, poll).unwrap();
        assert_eq!(due, now + Duration::from_millis(16));
        for ms in 1..16 {
            let tick = now + Duration::from_millis(ms);
            assert_eq!(
                StreamPreroll::preview_deadline(tick, Some(due), poll),
                Some(due)
            );
        }
        assert_eq!(
            StreamPreroll::preview_deadline(due, Some(due), poll),
            Some(due + Duration::from_millis(16))
        );
        assert_eq!(StreamPreroll::preview_deadline(now, Some(due), None), None);
    }
}
