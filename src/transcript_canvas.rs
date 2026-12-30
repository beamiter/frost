//! Session-local motion and exact pixel geometry for native transcripts.
//!
//! The terminal owns row provenance and reading anchors. This small adapter
//! keeps the fractional part between those rows and never feeds it to a PTY.

use jterm_core::transcript_canvas::CanvasMotion;
use std::time::Instant;

// A stable logical-pixel scale keeps motion tolerance independent of font zoom.
const ROW: f64 = 24.0;
const MAX_DISCRETE_STEP: f64 = 1.0 / 24.0;

#[derive(Debug, Default)]
pub struct TranscriptCanvas {
    motion: CanvasMotion,
    enabled: bool,
    parked: bool,
    following: bool,
    applied_row: usize,
    extent: usize,
    viewport_rows: usize,
    columns: usize,
    text_selection_active: bool,
    frame: Option<Instant>,
    last_scroll: Option<Instant>,
    // Only an idle-to-moving wheel submits an 8 ms preview. Its very next
    // visible paint may be delayed independently of the rest of the gesture.
    wheel_preview: Option<Instant>,
    // Distance from the visible position to the last discrete input target.
    // Live output and explicit follow-live use the unmodified wall clock.
    discrete_travel: Option<f64>,
}

impl TranscriptCanvas {
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    pub fn following(&self) -> bool {
        self.enabled && self.following
    }
    pub fn animating(&self) -> bool {
        self.enabled && self.motion.is_animating()
    }
    pub fn row(&self) -> usize {
        (self.motion.position() / ROW).floor().max(0.0) as usize
    }
    pub fn fraction(&self) -> f32 {
        ((self.motion.position() / ROW).fract()) as f32
    }
    pub fn position_rows(&self) -> f64 {
        self.motion.position() / ROW
    }

    /// Only user-driven travel should defer background animation. Live PTY
    /// output uses the same frame clock, but must not renew this timestamp.
    pub fn last_scroll(&self) -> Option<Instant> {
        self.last_scroll.filter(|_| self.enabled)
    }

    /// Restore a newly visible pane before its first paint. Hidden output is
    /// already in the document; it must not be replayed as a scroll animation.
    /// A reader keeps the exact fractional position rather than being sent live.
    pub fn resume_visible(&mut self) {
        if self.enabled && self.following {
            self.motion.jump_to(0.0);
        } else {
            self.motion.cancel();
        }
        self.frame = None;
        self.wheel_preview = None;
    }

    pub fn disable(&mut self) {
        self.motion.cancel();
        self.enabled = false;
        self.parked = false;
        self.frame = None;
    }

    /// OSC completion and the next prompt can arrive in different reads. The
    /// native interval still owns input; park only the reader's sub-row offset.
    pub fn park(&mut self) {
        if self.enabled {
            self.motion.cancel();
            self.parked = true;
            self.enabled = false;
            self.frame = None;
        }
    }

    /// `anchored_row` comes from the real raw/synthetic document anchor. When
    /// output grows above a reader, both presented position and destination
    /// move by that exact amount; the fractional screen position stays fixed.
    pub fn reconcile(
        &mut self,
        anchored_row: usize,
        extent: usize,
        viewport_rows: usize,
        columns: usize,
    ) {
        let reset = !self.enabled || self.viewport_rows != viewport_rows || self.columns != columns;
        // Keep the old coordinate available until the anchor rebase has been
        // applied. Clamping a trimmed document first would lose its fraction.
        self.motion
            .set_bounds(0.0, extent.max(self.extent) as f64 * ROW);
        if reset {
            self.wheel_preview = None;
            self.discrete_travel = None;
            // Resize and parked prompt transitions retain the reader's exact
            // sub-row anchor. A zero whole-row anchor is not proof that the
            // reader wants to follow: they may be only a fraction above live.
            let retain_owner = self.enabled || self.parked;
            let retain_fraction = retain_owner && !self.following;
            let fraction = if retain_fraction {
                f64::from(self.fraction())
            } else {
                0.0
            };
            let position = if retain_owner && self.following {
                0.0
            } else {
                anchored_row as f64 + fraction
            };
            self.motion.jump_to(position * ROW);
            if !retain_owner {
                self.following = anchored_row == 0;
            }
        } else if self.following {
            let growth = extent as f64 - self.extent as f64;
            if growth != 0.0 {
                self.discrete_travel = None;
            }
            // A burst of thousands of lines must not replay hidden output.
            // Two visible screens are sufficient to retain a spatial origin.
            self.motion.shift(growth * ROW);
            let limit = (viewport_rows.saturating_mul(2).max(1) as f64) * ROW;
            if self.motion.position() > limit {
                self.motion.jump_to(limit);
            }
            self.motion.set_target(0.0);
        } else {
            self.motion
                .shift((anchored_row as f64 - self.applied_row as f64) * ROW);
        }
        self.motion.set_bounds(0.0, extent as f64 * ROW);
        self.extent = extent;
        self.viewport_rows = viewport_rows;
        self.columns = columns;
        self.enabled = true;
        self.parked = false;
        if self.motion.is_animating() && self.frame.is_none() {
            self.frame = Some(Instant::now());
        }
    }

    pub fn applied(&mut self, row: usize) {
        self.applied_row = row;
    }

    /// Mouse wheels provide notches; touchpads provide already integrated
    /// physical movement. Never add a second inertia filter to the latter.
    pub fn scroll(&mut self, delta_rows: f64, precise: bool, now: Instant) -> bool {
        if !self.enabled || !delta_rows.is_finite() || delta_rows == 0.0 {
            return false;
        }
        let before = self.row();
        self.wheel_preview = None;
        let position = self.motion.position();
        if precise {
            self.motion
                .jump_to(self.motion.position() + delta_rows * ROW);
        } else {
            // Retarget at the input event's time, not the preceding paint.
            // Resetting the clock on each notch without integrating loses
            // all time between frequent wheel events and starves motion.
            // On a stalled frame a reversal must cancel at the position
            // actually seen, before advancing any more of the old notch.
            let reversing = (self.motion.target() - self.motion.position()) * delta_rows < 0.0;
            let delayed_reversal = reversing
                && self.discrete_travel.is_some()
                && self.frame.is_some_and(|previous| {
                    now.saturating_duration_since(previous).as_secs_f64() > MAX_DISCRETE_STEP
                });
            if !delayed_reversal {
                self.advance(now);
            }
            self.motion.scroll_by(delta_rows * ROW);
        }
        self.following = self.motion.target() <= 0.0;
        self.discrete_travel = (!precise && self.motion.is_animating())
            .then(|| (self.motion.target() - self.motion.position()).abs());
        if self.frame.is_none_or(|previous| now > previous) {
            self.frame = Some(now);
        }
        if self.motion.position() != position || self.discrete_travel.is_some() {
            self.last_scroll = self.frame;
        }
        before != self.row()
    }

    /// Iced starts listening for redraws after the input update. Give that
    /// update a small initial displacement instead of submitting an unchanged
    /// frame and waiting a full render cycle before moving. The integration
    /// clock includes this interval, so later frames never apply it twice.
    /// Invoke once per idle-to-moving discrete gesture, never for raw pixels.
    pub fn present_wheel_start(&mut self, now: Instant) -> bool {
        let changed = self.advance(now + std::time::Duration::from_micros(8_333));
        self.wheel_preview = self.discrete_travel.is_some().then_some(now);
        changed
    }

    pub fn advance(&mut self, now: Instant) -> bool {
        self.advance_redraw(now, now)
    }

    /// Measure suspension to the start of a redraw. Its notification can
    /// spend seconds in a software paint and the event queue. Integrate at
    /// delivery time so an old notification never rewinds the motion clock.
    pub fn advance_redraw(&mut self, started: Instant, now: Instant) -> bool {
        if !self.animating() {
            self.frame = None;
            return false;
        }
        let before = self.row();
        // A presented-frame subscription can still deliver an event queued
        // before the latest wheel input. Never move the integration clock
        // backwards: the next frame must include only time after that input.
        let Some(previous) = self.frame else {
            self.frame = Some(now);
            return false;
        };
        if now <= previous {
            return false;
        }
        if self.wheel_preview.is_some_and(|input| started < input) {
            // This redraw predates the notch and cannot have drawn its preview.
            return false;
        }
        let elapsed = now.duration_since(previous).as_secs_f64();
        // A busy software renderer can take longer than the shared spring's
        // suspension timeout to paint one frame. Pace the main part of a
        // discrete gesture at no more than one 24 Hz step per update. The
        // final third can settle normally, regardless of wheel sensitivity.
        // Consume the full interval so no time debt leaks into the next key.
        // A delayed first paint can leave just the preview visible. Give it
        // one paced step if painting began within two seconds, without turning
        // later stalls, reversals or a hidden pane's resume into slow motion.
        let first_paint = self.wheel_preview.take().is_some_and(|input| {
            started.saturating_duration_since(input) < std::time::Duration::from_secs(2)
        });
        let remaining = (self.motion.target() - self.motion.position()).abs();
        let dt = if (elapsed < 1.0 || first_paint)
            && self.discrete_travel.is_some_and(|d| remaining > d / 3.0)
        {
            elapsed.min(MAX_DISCRETE_STEP)
        } else {
            elapsed
        };
        self.frame = Some(now);
        if self.discrete_travel.is_some() {
            self.last_scroll = Some(now);
        }
        self.motion.advance(dt);
        if !self.motion.is_animating() {
            self.discrete_travel = None;
            self.frame = None;
        }
        before != self.row()
    }

    /// A new selection pauses motion once. Keeping selected text must not
    /// cancel later wheel/page navigation on every output or animation frame.
    pub fn set_text_selection_active(&mut self, active: bool) {
        if active && !self.text_selection_active {
            self.cancel();
        }
        if active {
            // Reaching the live edge with selected text is still a reading
            // operation, not permission for later output to move the view.
            self.following = false;
        }
        self.text_selection_active = active;
    }

    pub fn cancel(&mut self) {
        self.motion.cancel();
        self.following = false;
        self.frame = None;
    }

    pub fn set_reduced_motion(&mut self, reduced: bool) -> bool {
        let before = self.row();
        self.motion.set_reduced_motion(reduced);
        before != self.row()
    }

    pub fn follow_live(&mut self, now: Instant) {
        self.following = true;
        self.discrete_travel = None;
        self.motion.set_target(0.0);
        self.frame = self.motion.is_animating().then_some(now);
    }

    /// Explicit navigation, editing and scrollbar grabs are immediate. Their
    /// destination must not inherit an older wheel or live-follow trajectory.
    pub fn seek(&mut self, rows: f64) {
        if !rows.is_finite() {
            return;
        }
        self.parked = false;
        self.motion.jump_to(rows * ROW);
        self.following = self.motion.position() == 0.0;
        self.applied_row = self.row();
        self.frame = None;
    }

    pub fn navigate(&mut self, row: usize) {
        self.parked = false;
        self.motion.jump_to(row as f64 * ROW);
        self.following = row == 0;
        self.applied_row = row;
        self.frame = None;
    }
}

/// The same affine map drives glyphs, cards, cursor, IME and pointer mapping.
/// `dock_start` is in the materialized array (including the extra head row).
#[derive(Clone, Copy, Debug, Default)]
pub struct CanvasGeometry {
    pub head: bool,
    pub fraction: f32,
    pub dock_start: Option<usize>,
}

impl CanvasGeometry {
    pub fn for_view(
        canvas: &TranscriptCanvas,
        head: bool,
        chat_rows: &[crate::chat_mode::ChatRow],
    ) -> Self {
        if !canvas.enabled() || !head {
            return Self::default();
        }
        Self {
            head,
            fraction: canvas.fraction(),
            dock_start: chat_rows
                .iter()
                .position(|row| row.role == crate::chat_mode::ChatRole::Composer),
        }
    }

    pub fn offset(self, row: usize, cell_h: f32) -> f32 {
        if !self.head {
            return 0.0;
        }
        if self.dock_start.is_some_and(|start| row >= start) {
            -cell_h
        } else {
            (self.fraction - 1.0) * cell_h
        }
    }

    pub fn y(self, origin: f32, row: usize, cell_h: f32) -> f32 {
        origin + row as f32 * cell_h + self.offset(row, cell_h)
    }

    pub fn row(self, relative_y: f32, cell_h: f32, rows: usize) -> usize {
        let cell_h = cell_h.max(1.0);
        let dock = self
            .dock_start
            .filter(|start| self.head && relative_y >= start.saturating_sub(1) as f32 * cell_h);
        let shift = dock.map_or_else(|| self.offset(0, cell_h), |_| -cell_h);
        ((relative_y - shift).max(0.0) / cell_h)
            .floor()
            .min(rows.saturating_sub(1) as f32) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn user_scroll_activity_tracks_subrow_input_and_wheel_frames_but_not_output() {
        let mut canvas = TranscriptCanvas::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        canvas.reconcile(0, 100, 25, 80);
        canvas.scroll(-1., true, start);
        assert_eq!(canvas.last_scroll(), None, "clamped at the live edge");
        assert!(!canvas.scroll(0.25, true, at(1)));
        assert_eq!(canvas.last_scroll(), Some(at(1)));
        canvas.scroll(3., false, at(2));
        assert_eq!(canvas.last_scroll(), Some(at(2)));
        canvas.advance(at(410));
        assert_eq!(canvas.last_scroll(), Some(at(410)));
        canvas.follow_live(at(420));
        canvas.reconcile(0, 101, 25, 80);
        canvas.advance(at(550));
        assert_eq!(canvas.last_scroll(), Some(at(410)));
        canvas.park();
        assert_eq!(canvas.last_scroll(), None);
    }

    #[test]
    fn remapped_live_canvas_does_not_replay_hidden_output() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(0, 100, 25, 80);
        canvas.applied(0);
        // Hidden panes still refresh on each PTY batch but receive no frames.
        for extent in 101..=10_000 {
            canvas.reconcile(0, extent, 25, 80);
            canvas.applied(canvas.row());
        }
        assert!(canvas.animating());
        canvas.resume_visible();
        assert_eq!(canvas.position_rows(), 0.0);
        assert!(canvas.following());
        assert!(!canvas.animating());
        canvas.reconcile(0, 10_000, 25, 80);
        assert_eq!(canvas.position_rows(), 0.0);
        assert!(!canvas.animating());
        // Subsequent visible output retains normal smooth live-follow.
        canvas.reconcile(0, 10_001, 25, 80);
        assert!(canvas.animating());
    }

    #[test]
    fn remapped_reader_keeps_fraction_and_does_not_resume_old_wheel() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(40, 100, 25, 80);
        canvas.applied(40);
        canvas.scroll(0.25, true, Instant::now());
        canvas.scroll(23.0, false, Instant::now());
        let position = canvas.position_rows();
        canvas.resume_visible();
        assert_eq!(canvas.position_rows(), position);
        assert!(!canvas.following());
        assert!(!canvas.animating());
    }

    #[test]
    fn selected_text_does_not_truncate_page_or_wheel_navigation() {
        for delta in [23.0, 3.0, -23.0, -3.0, -40.0] {
            let mut canvas = TranscriptCanvas::default();
            canvas.reconcile(40, 100, 25, 80);
            canvas.applied(40);
            canvas.set_text_selection_active(true);
            let start = Instant::now();
            canvas.scroll(delta, false, start);
            for frame in 1..=120 {
                canvas.advance(start + Duration::from_millis(frame * 16));
                // Session refresh repeats this on output and every whole-row
                // animation update, while the same selection remains present.
                canvas.set_text_selection_active(true);
                canvas.reconcile(canvas.applied_row, 100, 25, 80);
                canvas.applied(canvas.row());
            }
            assert!(!canvas.animating());
            assert!((canvas.position_rows() - (40.0 + delta)).abs() < 0.001);
        }
    }

    #[test]
    fn selected_navigation_survives_continuous_output_rebases() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(40, 100, 25, 80);
        canvas.applied(40);
        canvas.set_text_selection_active(true);
        let start = Instant::now();
        canvas.scroll(23.0, false, start);
        for frame in 1..=120 {
            canvas.advance(start + Duration::from_millis(frame * 16));
            canvas.set_text_selection_active(true);
            // Output appends above the last materialized reading anchor.
            canvas.reconcile(canvas.applied_row + 1, 100 + frame as usize, 25, 80);
            canvas.applied(canvas.row());
        }
        assert!(!canvas.animating());
        assert!((canvas.position_rows() - 183.0).abs() < 0.001);
        assert!(!canvas.following());
    }

    #[test]
    fn new_selection_still_pauses_pending_motion() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(0, 100, 25, 80);
        canvas.reconcile(0, 105, 25, 80);
        assert!(canvas.animating());
        canvas.set_text_selection_active(true);
        assert!(!canvas.animating());
        assert!(!canvas.following());
        canvas.set_text_selection_active(false);
        canvas.scroll(20.0, false, Instant::now());
        assert!(canvas.animating());
        canvas.set_text_selection_active(true);
        assert!(!canvas.animating());
    }

    #[test]
    fn touchpad_retains_every_fraction_without_a_timer() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(0, 100, 25, 80);
        canvas.scroll(0.125, true, Instant::now());
        assert_eq!(canvas.row(), 0);
        assert_eq!(canvas.fraction(), 0.125);
        assert!(!canvas.following());
        assert!(!canvas.animating());
    }

    #[test]
    fn resize_preserves_subrow_reader_without_reenabling_follow() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(0, 100, 25, 80);
        canvas.scroll(0.375, true, Instant::now());
        canvas.applied(0);
        canvas.reconcile(0, 95, 30, 80);
        assert_eq!(canvas.position_rows(), 0.375);
        assert!(!canvas.following());
        assert!(!canvas.animating());
        canvas.reconcile(5, 100, 30, 80);
        assert_eq!(canvas.position_rows(), 5.375);
    }

    #[test]
    fn resize_rebases_reader_and_retires_old_wheel_destination() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(7, 100, 25, 80);
        canvas.scroll(0.375, true, Instant::now());
        canvas.scroll(3.0, false, Instant::now());
        assert!(canvas.animating());
        canvas.reconcile(10, 103, 30, 80);
        assert_eq!(canvas.position_rows(), 10.375);
        assert!(!canvas.animating());
        assert!(!canvas.following());
    }

    #[test]
    fn width_only_reflow_rebases_fraction_and_retires_old_wheel_destination() {
        let mut canvas = TranscriptCanvas::default();
        let now = Instant::now();
        canvas.reconcile(7, 100, 25, 80);
        canvas.applied(7);
        canvas.scroll(0.375, true, now);
        canvas.scroll(3.0, false, now);
        assert!(canvas.animating());
        canvas.reconcile(12, 160, 25, 40);
        assert_eq!(canvas.position_rows(), 12.375);
        assert!(!canvas.animating());
        assert!(!canvas.following());
        canvas.applied(12);
        canvas.reconcile(12, 160, 25, 40);
        assert_eq!(canvas.position_rows(), 12.375);
    }

    #[test]
    fn width_only_reflow_keeps_live_follow_at_tail() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(0, 100, 25, 80);
        canvas.reconcile(0, 105, 25, 80);
        assert!(canvas.animating());
        canvas.reconcile(10, 180, 25, 40);
        assert_eq!(canvas.position_rows(), 0.0);
        assert!(canvas.following());
        assert!(!canvas.animating());
    }

    #[test]
    fn resize_keeps_live_follow_ownership_during_streaming_animation() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(0, 100, 25, 80);
        canvas.reconcile(0, 105, 25, 80);
        assert!(canvas.animating());
        canvas.reconcile(5, 100, 30, 80);
        assert_eq!(canvas.position_rows(), 0.0);
        assert!(canvas.following());
        assert!(!canvas.animating());
    }

    #[test]
    fn streamed_output_preserves_readers_fraction_and_pending_destination() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(4, 100, 25, 80);
        canvas.applied(4);
        canvas.scroll(0.375, true, Instant::now());
        canvas.reconcile(11, 107, 25, 80);
        assert_eq!(canvas.position_rows(), 11.375);
        assert!(!canvas.animating());
    }

    #[test]
    fn live_output_moves_continuously_and_settles_without_idle_frames() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(0, 10, 25, 80);
        canvas.reconcile(0, 12, 25, 80);
        assert_eq!(canvas.position_rows(), 2.0);
        assert!(canvas.animating());
        let start = Instant::now();
        for tick in 1..=100 {
            canvas.advance(start + Duration::from_secs_f64(tick as f64 / 120.0));
        }
        assert_eq!(canvas.position_rows(), 0.0);
        assert!(!canvas.animating());
        assert!(canvas.following());
    }

    #[test]
    fn wheel_input_frame_moves_immediately_without_double_integration() {
        let now = Instant::now();
        let mut first = TranscriptCanvas::default();
        let mut regular = TranscriptCanvas::default();
        for canvas in [&mut first, &mut regular] {
            canvas.reconcile(12, 100, 25, 80);
            canvas.applied(12);
            canvas.scroll(3.0, false, now);
        }
        assert!(!first.present_wheel_start(now));
        let presented = first.position_rows();
        assert!(presented > 12.0 && presented < 12.2);
        first.advance(now + Duration::from_millis(5));
        assert_eq!(first.position_rows(), presented);
        for ms in [16, 32, 150, 380, 600] {
            let frame = now + Duration::from_millis(ms);
            first.advance(frame);
            regular.advance(frame);
            assert!((first.position_rows() - regular.position_rows()).abs() < 1e-9);
        }
        assert_eq!(first.position_rows(), 15.0);
        assert!(!first.animating());
        first.set_reduced_motion(true);
        first.scroll(-3.0, false, now);
        first.present_wheel_start(now);
        assert_eq!(first.position_rows(), 12.0);
        assert!(!first.animating());
    }

    #[test]
    fn slow_wheel_frames_preserve_intermediate_travel_and_exact_destination() {
        // A software paint can take 400–500 ms even with a visible window.
        // Include a downward notch that ends exactly on the live edge.
        for (origin, delta) in [(20, 1.0), (20, 3.0), (3, -3.0), (20, 10.0)] {
            for interval in [75, 150, 435, 506] {
                let mut canvas = TranscriptCanvas::default();
                canvas.reconcile(origin, 1_000, 25, 80);
                canvas.applied(origin);
                let start = Instant::now();
                canvas.scroll(delta, false, start);
                canvas.present_wheel_start(start);
                let progress =
                    |canvas: &TranscriptCanvas| (canvas.position_rows() - origin as f64) / delta;
                let mut previous = progress(&canvas);
                assert!(previous > 0.0 && previous < 0.1);
                for frame in 1..=12 {
                    if canvas.advance(start + Duration::from_millis(interval * frame)) {
                        canvas.reconcile(canvas.applied_row, 1_000, 25, 80);
                        canvas.applied(canvas.row());
                    }
                    let current = progress(&canvas);
                    assert!((previous..=1.0).contains(&current));
                    assert!(
                        current - previous <= 0.5,
                        "{interval} ms: {previous} -> {current}"
                    );
                    if frame <= 2 {
                        assert!(current > previous && current < 1.0);
                    }
                    previous = current;
                }
                assert_eq!(canvas.position_rows(), origin as f64 + delta);
                assert!(!canvas.animating());
                assert_eq!(canvas.frame, None);
            }
        }
    }

    #[test]
    fn a_visible_wheel_keeps_one_intermediate_step_after_a_stalled_initial_paint() {
        // The first submitted frame can arrive over a second after the notch.
        // Do not jump directly from its two-pixel preview to the destination.
        for origin in [3, 20] {
            let delta = if origin == 3 { -3.0 } else { 3.0 };
            for delay in [1_009, 1_181, 1_731, 1_999] {
                let start = Instant::now();
                let mut canvas = TranscriptCanvas::default();
                canvas.reconcile(origin, 1_000, 25, 80);
                canvas.applied(origin);
                canvas.scroll(delta, false, start);
                canvas.present_wheel_start(start);
                let progress =
                    |view: &TranscriptCanvas| (view.position_rows() - origin as f64) / delta;
                let preview = progress(&canvas);
                let next = start + Duration::from_millis(delay);
                canvas.advance(next);
                let middle = progress(&canvas);
                assert!(
                    middle > preview && middle - preview <= 0.5,
                    "{delay}: {preview} -> {middle}"
                );
                assert!(canvas.animating());
                canvas.advance(next + Duration::from_millis(16));
                assert!(progress(&canvas) > middle && progress(&canvas) < 1.0);
                // A second long pause must still catch up to the destination.
                canvas.advance(next + Duration::from_millis(1_120));
                assert!(!canvas.animating());
                assert_eq!(progress(&canvas), 1.0);
            }
        }
    }

    #[test]
    fn a_slow_redraw_is_distinct_from_a_window_that_was_not_painting() {
        for delayed_start in [false, true] {
            let mut canvas = TranscriptCanvas::default();
            canvas.reconcile(20, 1_000, 25, 80);
            canvas.applied(20);
            let now = Instant::now();
            canvas.scroll(3.0, false, now);
            canvas.present_wheel_start(now);
            let preview = canvas.position_rows();
            let delivered = now + Duration::from_millis(2_535);
            let started = if delayed_start {
                delivered
            } else {
                now + Duration::from_millis(30)
            };
            canvas.advance_redraw(started, delivered);
            if delayed_start {
                assert_eq!(canvas.position_rows(), 23.0);
                assert!(!canvas.animating());
            } else {
                let middle = canvas.position_rows();
                assert!(middle > preview && middle - preview <= 1.5);
                assert!(canvas.animating());
                // No catch-up debt from the time the renderer spent painting.
                canvas.advance_redraw(delivered, delivered + Duration::from_millis(16));
                assert!((middle..23.0).contains(&canvas.position_rows()));
                // A second long stall still settles the animation.
                canvas.advance_redraw(delivered, delivered + Duration::from_millis(1_200));
                assert_eq!(canvas.position_rows(), 23.0);
                assert!(!canvas.animating());
            }
        }
    }

    #[test]
    fn hidden_or_suspended_wheels_never_replay_the_preview() {
        for hidden in [true, false] {
            let mut canvas = TranscriptCanvas::default();
            canvas.reconcile(20, 1_000, 25, 80);
            let now = Instant::now();
            canvas.scroll(3.0, false, now);
            canvas.present_wheel_start(now);
            let preview = canvas.position_rows();
            if hidden {
                canvas.resume_visible();
                canvas.advance(now + Duration::from_millis(1_200));
                assert_eq!(canvas.position_rows(), preview);
            } else {
                canvas.advance(now + Duration::from_millis(2_010));
                assert_eq!(canvas.position_rows(), 23.0);
            }
            assert!(!canvas.animating());
        }
    }

    #[test]
    fn delayed_reversal_starts_at_the_visible_position_and_drops_elapsed_time() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(20, 1_000, 25, 80);
        canvas.applied(20);
        let now = Instant::now();
        canvas.scroll(3.0, false, now);
        canvas.present_wheel_start(now);
        let before = canvas.position_rows();
        let reversed = now + Duration::from_millis(400);
        canvas.scroll(-3.0, false, reversed);
        assert_eq!(canvas.position_rows(), before);
        canvas.advance(reversed + Duration::from_millis(16));
        assert!(canvas.position_rows() < before);
        canvas.advance(reversed + Duration::from_secs(2));
        assert!((canvas.position_rows() - (before - 3.0)).abs() < 1e-10);
        assert!(!canvas.animating());
    }

    #[test]
    fn timely_wheels_and_live_follow_keep_the_shared_spring_clock() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(20, 1_000, 25, 80);
        let start = Instant::now();
        canvas.scroll(3.0, false, start);
        let mut reference = canvas.motion.clone();
        let mut now = start;
        for ms in [8, 16, 33, 40, 8, 16] {
            let interval = Duration::from_millis(ms);
            now += interval;
            canvas.advance(now);
            reference.advance(interval.as_secs_f64());
            assert_eq!(canvas.motion.position(), reference.position());
            assert_eq!(canvas.motion.velocity(), reference.velocity());
        }
        canvas.follow_live(now);
        canvas.advance(now + Duration::from_millis(450));
        assert_eq!(canvas.position_rows(), 0.0);
        assert!(!canvas.animating());
    }

    #[test]
    fn queued_frame_before_input_does_not_rewind_the_motion_clock() {
        let mut canvas = TranscriptCanvas::default();
        let mut reference = TranscriptCanvas::default();
        let now = Instant::now();
        for motion in [&mut canvas, &mut reference] {
            motion.reconcile(0, 100, 25, 80);
            motion.scroll(3.0, false, now);
        }
        assert!(!canvas.advance(now - Duration::from_millis(40)));
        assert_eq!(canvas.position_rows(), 0.0);
        canvas.advance(now + Duration::from_millis(16));
        reference.advance(now + Duration::from_millis(16));
        assert_eq!(canvas.position_rows(), reference.position_rows());
        assert!(canvas.animating());
    }

    #[test]
    fn wheel_reversal_and_explicit_navigation_retire_old_motion() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(20, 100, 25, 80);
        canvas.applied(20);
        let now = Instant::now();
        canvas.scroll(6.0, false, now);
        canvas.advance(now + Duration::from_millis(16));
        let before = canvas.position_rows();
        canvas.scroll(-3.0, false, now + Duration::from_millis(16));
        canvas.advance(now + Duration::from_millis(32));
        assert!(canvas.position_rows() < before);
        canvas.navigate(0);
        assert!(!canvas.animating());
        assert!(canvas.following());
    }

    #[test]
    fn frequent_wheel_events_preserve_time_between_paints() {
        let mut canvas = TranscriptCanvas::default();
        let mut reference = TranscriptCanvas::default();
        let now = Instant::now();
        for motion in [&mut canvas, &mut reference] {
            motion.reconcile(20, 1_000, 25, 80);
            motion.applied(20);
            motion.scroll(3.0, false, now);
        }
        for tick in 1..=10 {
            let time = now + Duration::from_millis(tick * 8);
            // Explicit integration describes the same input trajectory on
            // a display that paints before every input instead of coalescing.
            reference.advance(time);
            reference.scroll(1.0, false, time);
            canvas.scroll(1.0, false, time);
        }
        assert!(canvas.position_rows() > 20.0);
        assert_eq!(canvas.position_rows(), reference.position_rows());
        let paint = now + Duration::from_millis(96);
        canvas.advance(paint);
        reference.advance(paint);
        assert_eq!(canvas.position_rows(), reference.position_rows());
        for tick in 1..=120 {
            canvas.advance(paint + Duration::from_millis(tick * 8));
        }
        assert_eq!(canvas.position_rows(), 33.0);
        assert!(!canvas.animating());
        assert_eq!(canvas.frame, None);
        assert!(!canvas.advance(paint + Duration::from_secs(2)));
    }

    #[test]
    fn precision_input_takes_over_without_adding_old_wheel_momentum() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(20, 1_000, 25, 80);
        let now = Instant::now();
        canvas.scroll(3.0, false, now);
        canvas.advance(now + Duration::from_millis(16));
        let before = canvas.position_rows();
        canvas.scroll(0.125, true, now + Duration::from_millis(24));
        assert!((canvas.position_rows() - before - 0.125).abs() < 1e-12);
        assert!(!canvas.animating());
        let held = canvas.position_rows();
        canvas.advance(now + Duration::from_millis(40));
        assert_eq!(canvas.position_rows(), held);
    }

    #[test]
    fn dense_wheel_with_reduced_motion_is_immediate_and_finite() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(20, 1_000, 25, 80);
        canvas.set_reduced_motion(true);
        let now = Instant::now();
        for tick in 0..10 {
            canvas.scroll(1.0, false, now + Duration::from_millis(tick * 8));
            assert_eq!(canvas.position_rows(), 21.0 + tick as f64);
            assert!(!canvas.animating());
        }
    }

    #[test]
    fn zero_delta_does_not_cancel_live_follow_or_rewind_input_clock() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(0, 100, 25, 80);
        canvas.reconcile(0, 105, 25, 80);
        let before = canvas.position_rows();
        let clock = canvas.frame;
        assert!(!canvas.scroll(0.0, true, Instant::now()));
        assert_eq!(canvas.position_rows(), before);
        assert_eq!(canvas.frame, clock);
        assert!(canvas.following());
        assert!(canvas.animating());
    }

    #[test]
    fn queued_wheel_event_does_not_rewind_the_motion_clock() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(20, 1_000, 25, 80);
        let now = Instant::now();
        canvas.scroll(3.0, false, now);
        canvas.advance(now + Duration::from_millis(16));
        canvas.scroll(1.0, false, now + Duration::from_millis(8));
        assert_eq!(canvas.frame, Some(now + Duration::from_millis(16)));
    }

    #[test]
    fn duplicate_and_late_events_share_the_latest_integration_frontier() {
        let mut canvas = TranscriptCanvas::default();
        let mut reference = TranscriptCanvas::default();
        let now = Instant::now();
        let frontier = now + Duration::from_millis(24);
        for motion in [&mut canvas, &mut reference] {
            motion.reconcile(20, 1_000, 25, 80);
            motion.scroll(3.0, false, now);
            motion.advance(frontier);
            motion.scroll(1.0, false, frontier);
        }
        let before = canvas.position_rows();
        assert!(!canvas.advance(frontier));
        assert!(!canvas.advance(now + Duration::from_millis(8)));
        assert_eq!(canvas.position_rows(), before);
        canvas.scroll(1.0, false, now + Duration::from_millis(16));
        reference.scroll(1.0, false, frontier);
        assert_eq!(canvas.frame, Some(frontier));
        let next = now + Duration::from_millis(40);
        canvas.advance(next);
        reference.advance(next);
        assert_eq!(canvas.position_rows(), reference.position_rows());
    }

    #[test]
    fn trimmed_history_rebases_before_clamping_and_preserves_fraction() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(99, 100, 25, 80);
        canvas.applied(99);
        canvas.scroll(0.375, true, Instant::now());
        canvas.reconcile(89, 90, 25, 80);
        assert_eq!(canvas.position_rows(), 89.375);
    }

    #[test]
    fn return_to_live_is_animated_unless_desktop_requests_reduced_motion() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(20, 100, 25, 80);
        canvas.follow_live(Instant::now());
        assert!(canvas.following());
        assert!(canvas.animating());
        assert_eq!(canvas.position_rows(), 20.0);
        assert!(canvas.set_reduced_motion(true));
        assert_eq!(canvas.position_rows(), 0.0);
        assert!(!canvas.animating());
        canvas.scroll(0.125, true, Instant::now());
        assert_eq!(canvas.fraction(), 0.125);
    }

    #[test]
    fn between_prompt_reads_park_fraction_without_replaying_motion() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(7, 100, 25, 80);
        canvas.applied(7);
        canvas.scroll(0.375, true, Instant::now());
        canvas.park();
        assert!(!canvas.enabled());
        assert!(!canvas.animating());
        canvas.reconcile(10, 103, 25, 80);
        assert_eq!(canvas.position_rows(), 10.375);
        assert!(!canvas.animating());
        assert!(!canvas.following());
    }

    #[test]
    fn absolute_scrollbar_seek_retires_motion_and_preserves_fraction() {
        let mut canvas = TranscriptCanvas::default();
        canvas.reconcile(0, 200, 20, 80);
        canvas.scroll(30.0, false, Instant::now());
        canvas.seek(17.375);
        assert_eq!(canvas.position_rows(), 17.375);
        assert_eq!(canvas.row(), 17);
        assert!(!canvas.following());
        assert!(!canvas.animating());
        canvas.seek(0.0);
        assert!(canvas.following());
    }

    #[test]
    fn geometry_keeps_dock_fixed_and_hit_testing_matches_fractional_ink() {
        for fraction in [0.0, 0.125, 0.5, 0.999] {
            let geometry = CanvasGeometry {
                head: true,
                fraction,
                dock_start: Some(8),
            };
            for row in (1..7).chain(8..11) {
                let y = geometry.y(6.0, row, 21.5);
                assert_eq!(geometry.row(y - 6.0 + 1.0, 21.5, 11), row);
            }
            assert_eq!(geometry.y(6.0, 8, 21.5), 6.0 + 7.0 * 21.5);
        }
    }
}
