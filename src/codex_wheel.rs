//! Display-only motion after a real local Codex wheel response.
use crate::terminal::ProjectedViewport;
use std::{
    cell::Cell,
    sync::Arc,
    time::{Duration, Instant},
};
#[path = "codex_preview/motion.rs"]
mod detector;

pub(crate) struct Transition {
    pub old: Arc<ProjectedViewport>,
    target: Arc<ProjectedViewport>,
    pub band: std::ops::Range<usize>,
    pub columns: std::ops::Range<usize>,
    pub rows: i32,
    clock: PresentationClock,
    duration: Duration,
}
struct PresentationClock {
    started: Cell<Option<Instant>>,
    created: Instant,
}
impl Default for PresentationClock {
    fn default() -> Self {
        Self {
            started: Cell::new(None),
            created: Instant::now(),
        }
    }
}
impl PresentationClock {
    fn remaining(&self, now: Instant, duration: Duration) -> f32 {
        if self.started.get().is_none()
            && now.saturating_duration_since(self.created) >= Duration::from_secs(1)
        {
            return 0.;
        }
        let elapsed = self
            .started
            .get()
            .map_or(Duration::ZERO, |start| now.saturating_duration_since(start));
        let t = ((elapsed + Duration::from_millis(8)).as_secs_f32() / duration.as_secs_f32())
            .clamp(0., 1.);
        (1. - t).powi(2)
    }
    fn begin(&self, now: Instant) {
        if self.started.get().is_none()
            && now.saturating_duration_since(self.created) < Duration::from_secs(1)
        {
            self.started.set(Some(now));
        }
    }
}
impl Transition {
    pub fn begin_paint(&self) {
        self.clock.begin(Instant::now());
    }
    pub fn remaining(&self) -> f32 {
        self.clock.remaining(Instant::now(), self.duration)
    }
}
#[derive(Default)]
pub(crate) struct Motion {
    pending: Option<(Instant, i32, Arc<ProjectedViewport>)>,
    pub transition: Option<Transition>,
    pending_duration: Duration,
    pending_text: Option<String>,
    scratch: String,
}
fn text(view: &ProjectedViewport, text: &mut String) {
    let rows = view.row_view();
    text.clear();
    text.reserve(rows.len() * (view.key().cols + 1));
    for (index, row) in rows.iter().enumerate() {
        if index != 0 {
            text.push('\n');
        }
        text.extend(row.iter().map(|cell| cell.character));
    }
}
impl Motion {
    pub fn has_deadline(&self) -> bool {
        self.pending.is_some() || self.transition.is_some()
    }
    pub fn tick(&mut self) {
        if self
            .pending
            .as_ref()
            .is_some_and(|(at, _, _)| at.elapsed() > Duration::from_millis(250))
        {
            self.pending = None;
            self.pending_text = None;
        }
        if self
            .transition
            .as_ref()
            .is_some_and(|t| t.remaining() <= 0.)
        {
            self.transition = None;
        }
    }

    pub fn cancel(&mut self) {
        self.pending = None;
        self.pending_text = None;
        self.scratch.clear();
        self.transition = None;
    }
    pub fn arm(&mut self, view: &Arc<ProjectedViewport>, direction: i32) {
        self.pending_duration = response_duration(
            self.transition
                .as_ref()
                .map(|t| (t.rows.signum(), t.remaining() > 0.)),
            direction,
        );
        if self
            .transition
            .as_ref()
            .is_some_and(|t| t.rows.signum() != direction)
        {
            self.transition = None;
        }
        self.pending_text = None;
        self.pending = Some((Instant::now(), direction, Arc::clone(view)));
    }
    pub fn output(&mut self, view: &Arc<ProjectedViewport>) {
        let Some((at, direction, old)) = self.pending.as_ref() else {
            if self.transition.as_ref().is_some_and(|t| {
                t.remaining() <= 0.
                    || (!Arc::ptr_eq(&t.target, view)
                        && t.band.clone().any(|row| {
                            let a = t.target.row_view().get(row);
                            let b = view.row_view().get(row);
                            match (a, b) {
                                (Some(a), Some(b)) if a.len() == b.len() => {
                                    t.columns.end > a.len()
                                        || t.columns.clone().any(|col| {
                                            a[col].character != b[col].character
                                                || t.target.native_cluster_text(row, col)
                                                    != view.native_cluster_text(row, col)
                                        })
                                }
                                _ => true,
                            }
                        }))
            }) {
                self.transition = None;
            }
            return;
        };
        if at.elapsed() > Duration::from_millis(250) {
            self.cancel();
            return;
        }
        if Arc::ptr_eq(old, view) {
            return;
        }
        let a = self.pending_text.get_or_insert_with(|| {
            let mut text_buffer = String::new();
            text(old, &mut text_buffer);
            text_buffer
        });
        text(view, &mut self.scratch);
        let b = &self.scratch;
        if *a == *b {
            return;
        }
        if let Some((shift, side)) =
            detector::detect_columns(a, b, *direction, |s| s.chars().count())
        {
            let cols = view.key().cols;
            if old.key().cols != cols || old.row_view().len() != view.row_view().len() {
                self.cancel();
                return;
            }
            let columns = side.range(cols);
            let (from, to) = if *direction > 0 {
                (old.as_ref(), view.as_ref())
            } else {
                (view.as_ref(), old.as_ref())
            };
            let distance = shift.rows.unsigned_abs() as usize;
            // The CLI may repaint SGR attributes, links and written-space
            // provenance while translating the same characters. Establish the
            // translation from text, including complete native graphemes.
            if !(shift.band.start..shift.band.end.saturating_sub(distance)).all(|row| {
                let Some(a) = from.row_view().get(row) else {
                    return false;
                };
                let Some(b) = to.row_view().get(row + distance) else {
                    return false;
                };
                a.len() == cols
                    && b.len() == cols
                    && columns.clone().all(|col| {
                        a[col].character == b[col].character
                            && from.native_cluster_text(row, col)
                                == to.native_cluster_text(row + distance, col)
                    })
            }) {
                self.cancel();
                return;
            }
            // A change of pane starts a fresh transition. Repeated input in
            // the same pane catches up without accumulating visual travel.
            let duration = if self.transition.as_ref().is_some_and(|t| {
                t.remaining() > 0. && t.rows.signum() == shift.rows.signum() && t.columns != columns
            }) {
                Duration::from_millis(64)
            } else {
                self.pending_duration
            };
            self.transition = Some(Transition {
                old: Arc::clone(old),
                target: Arc::clone(view),
                band: shift.band,
                columns,
                rows: shift.rows,
                clock: PresentationClock::default(),
                duration,
            });
            self.pending = None;
            self.pending_text = None;
        }
    }
}

fn response_duration(previous: Option<(i32, bool)>, direction: i32) -> Duration {
    Duration::from_millis(match previous {
        Some((prior, true)) if prior != direction => 44,
        Some((_, true)) => 48,
        _ => 64,
    })
}

#[cfg(test)]
mod timing_tests {
    use super::*;
    #[test]
    fn waiting_for_layout_does_not_consume_the_first_visible_transition() {
        let clock = PresentationClock::default();
        let now = Instant::now();
        let duration = Duration::from_millis(64);
        let lead = clock.remaining(now, duration);
        assert_eq!(
            clock.remaining(now + Duration::from_millis(500), duration),
            lead
        );
        assert_eq!(clock.remaining(now + Duration::from_secs(2), duration), 0.);
        let paint = now + Duration::from_millis(500);
        clock.begin(paint);
        assert_eq!(clock.remaining(paint, duration), lead);
        clock.begin(paint + Duration::from_millis(20));
        assert!(clock.remaining(paint + Duration::from_millis(20), duration) < lead);
        assert_eq!(clock.remaining(paint + duration, duration), 0.);
    }

    #[test]
    fn expired_unpainted_snapshot_cannot_restart_at_draw() {
        let clock = PresentationClock::default();
        let later = clock.created + Duration::from_secs(2);
        clock.begin(later);
        assert!(clock.started.get().is_none());
        assert_eq!(clock.remaining(later, Duration::from_millis(64)), 0.);
    }

    #[test]
    fn wheel_catches_up_and_reverses_without_extending_travel() {
        assert_eq!(response_duration(None, 1).as_millis(), 64);
        assert_eq!(response_duration(Some((1, true)), 1).as_millis(), 48);
        assert_eq!(response_duration(Some((1, true)), -1).as_millis(), 44);
        assert_eq!(response_duration(Some((-1, false)), 1).as_millis(), 64);
    }
}
