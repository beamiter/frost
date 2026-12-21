//! Display-only motion after a real local Codex wheel response.
use crate::terminal::ProjectedViewport;
use std::{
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
    started: Instant,
}
impl Transition {
    pub fn remaining(&self) -> f32 {
        let t = (self.started.elapsed().as_secs_f32() / 0.082).clamp(0., 1.);
        (1. - t).powi(2)
    }
}
#[derive(Default)]
pub(crate) struct Motion {
    pending: Option<(Instant, i32, Arc<ProjectedViewport>)>,
    pub transition: Option<Transition>,
}
fn text(view: &ProjectedViewport) -> String {
    view.row_view()
        .iter()
        .map(|row| row.iter().map(|c| c.character).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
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
        self.transition = None;
    }
    pub fn arm(&mut self, view: &Arc<ProjectedViewport>, direction: i32) {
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
        let a = text(old);
        let b = text(view);
        if a == b {
            return;
        }
        if let Some((shift, side)) = detector::detect_columns(&a, &b, *direction, |_| 1) {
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
            self.transition = Some(Transition {
                old: Arc::clone(old),
                target: Arc::clone(view),
                band: shift.band,
                columns,
                rows: shift.rows,
                started: Instant::now() - Duration::from_millis(6),
            });
            self.pending = None;
        }
    }
}
