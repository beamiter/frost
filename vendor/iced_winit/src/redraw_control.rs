//! Optional paint control for application updates.

use crate::core::time::{Duration, Instant};
use std::cell::Cell;
use winit::event::WindowEvent;

thread_local! {
    static INTENT: Cell<Intent> = const { Cell::new(Intent::Immediate) };
    static KEY_PAINT_HINT: Cell<Option<Intent>> = const { Cell::new(None) };
    static TERMINAL_CHANGED: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Intent {
    Unchanged,
    EchoRelease,
    AwaitEcho,
    TerminalOutput,
    Immediate,
}

/// Opt the current update out of a redraw when it leaves the view unchanged.
///
/// The shell still applies tasks, rebuilds the interface, and tracks
/// subscriptions. A native event, an already requested frame, or any other
/// changed update in the same batch can still request a redraw.
pub fn unchanged() {
    INTENT.set(Intent::Unchanged);
}

/// Let consecutive terminal-output paints share a pending redraw. Native input,
/// explicit redraws and other changed updates remain immediate.
pub fn terminal_output() {
    INTENT.set(Intent::TerminalOutput);
}

/// Record a plain key admitted to the PTY or its harmless key release.
pub fn note_echo_key(pressed: bool) {
    KEY_PAINT_HINT.set(Some(if pressed {
        Intent::AwaitEcho
    } else {
        Intent::EchoRelease
    }));
}

/// Apply the key hint only after the application has checked other UI work.
pub fn apply_echo_hint(eligible: bool) {
    if let Some(hint) = KEY_PAINT_HINT.get() {
        INTENT.set(if eligible { hint } else { Intent::Immediate });
    }
}

/// Mark visible terminal content independently of the redraw request source.
pub fn terminal_changed() {
    TERMINAL_CHANGED.set(true);
}

pub(crate) fn measure<T>(update: impl FnOnce() -> T) -> (T, Intent, bool) {
    let previous = INTENT.replace(Intent::Immediate);
    let previous_hint = KEY_PAINT_HINT.replace(None);
    let previous_changed = TERMINAL_CHANGED.replace(false);
    let result = update();
    KEY_PAINT_HINT.set(previous_hint);
    (
        result,
        INTENT.replace(previous),
        TERMINAL_CHANGED.replace(previous_changed),
    )
}

// Keep a fixed burst detection horizon. The slowest surfaces and verified
// Xwayland FIFO path share an update across approximately two 60 Hz vblanks.
const OUTPUT_INTERVAL: Duration = Duration::from_micros(33_333);
const BURST_THRESHOLD: u8 = 3;
const ECHO_WAIT: Duration = Duration::from_millis(4);

/// Eligibility proof and deferred sampling of the selected Xwayland output.
pub(crate) struct OutputMonitor {
    xwayland: bool,
    hardware_fifo: bool,
    pending: bool,
    previous_cost: Option<Duration>,
}

impl OutputMonitor {
    pub(crate) fn new(xwayland: bool) -> Self {
        Self {
            xwayland,
            hardware_fifo: false,
            pending: false,
            previous_cost: None,
        }
    }

    pub(crate) fn is_xwayland(&self) -> bool {
        self.xwayland
    }

    pub(crate) fn configured(
        &mut self,
        hardware_fifo: bool,
        refresh_rate: impl FnOnce() -> Option<u32>,
        output: &mut Option<TerminalOutput>,
    ) {
        self.hardware_fifo = hardware_fifo;
        self.pending = false;
        self.previous_cost = None;
        let _ = self.update(refresh_rate, output);
    }

    /// On expensive surfaces, avoid paying for both a key-only frame and
    /// its PTY echo. Two slow draws enable batching, two cheap ones retire it.
    /// This measures the cost of draw + present, not display refresh. Only
    /// the verified Xwayland FIFO path can impose spacing between presents.
    pub(crate) fn presented(
        &mut self,
        started: Instant,
        now: Instant,
        output: &mut Option<TerminalOutput>,
    ) {
        if let Some(active) = output.as_mut() {
            active.presented(now);
        }
        if self.xwayland && self.hardware_fifo {
            return;
        }

        let cost = now.saturating_duration_since(started);
        let Some(previous) = self.previous_cost.replace(cost) else {
            return;
        };
        if output.is_none() && previous.min(cost) >= 2 * ECHO_WAIT {
            *output = Some(TerminalOutput::new(Duration::ZERO));
        } else if output.is_some() && previous.max(cost) <= ECHO_WAIT {
            // begin_draw already consumed this window's pending deadline.
            *output = None;
        }

        // Two slow frames can leave a recovering renderer in batching mode
        // for a long time when it settles just above 4 ms. For output-only
        // bursts, budget twice the slower of the last two render costs.
        // Back off immediately on a spike, speed up only after confirmation.
        // This never imposes spacing on input or changes FIFO ordering.
        if !self.xwayland {
            if let Some(active) = output.as_mut() {
                active.burst_interval = previous
                    .max(cost)
                    .saturating_mul(2)
                    .clamp(Duration::from_micros(8_334), OUTPUT_INTERVAL);
            }
        }
    }

    pub(crate) fn window_event(&mut self, event: &WindowEvent) {
        if self.xwayland
            && self.hardware_fifo
            && matches!(
                event,
                WindowEvent::Moved(_)
                    | WindowEvent::ScaleFactorChanged { .. }
                    | WindowEvent::NativeMonitorChanged
            )
        {
            self.pending = true;
        }
    }

    /// Call after the native event returns so X11 has updated its selected monitor.
    /// A discarded redraw deadline must be replaced with an immediate redraw.
    pub(crate) fn refresh(
        &mut self,
        refresh_rate: impl FnOnce() -> Option<u32>,
        output: &mut Option<TerminalOutput>,
    ) -> bool {
        std::mem::take(&mut self.pending) && self.update(refresh_rate, output)
    }

    fn update(
        &self,
        refresh_rate: impl FnOnce() -> Option<u32>,
        output: &mut Option<TerminalOutput>,
    ) -> bool {
        let eligible_rate = (self.xwayland && self.hardware_fifo)
            .then(refresh_rate)
            .flatten()
            .filter(|rate| (55_000..=65_000).contains(rate));
        match eligible_rate {
            Some(rate) => {
                let spacing = monitor_period(rate) + Duration::from_micros(500);
                match output {
                    Some(output) => output.present_spacing = spacing,
                    None => *output = Some(TerminalOutput::new(spacing)),
                }
                false
            }
            None => output
                .take()
                .is_some_and(|output| output.deadline.is_some()),
        }
    }
}

fn monitor_period(millihertz: u32) -> Duration {
    Duration::from_nanos(1_000_000_000_000_u64.div_ceil(u64::from(millihertz)))
}

pub(crate) struct TerminalOutput {
    last_draw: Option<Instant>,
    last_output: Option<Instant>,
    last_present: Option<Instant>,
    present_spacing: Duration,
    burst_interval: Duration,
    waiting_for_echo: bool,
    terminal_pending: bool,
    consecutive: u8,
    pub(crate) deadline: Option<Instant>,
}

impl TerminalOutput {
    fn new(present_spacing: Duration) -> Self {
        Self {
            last_draw: None,
            last_output: None,
            last_present: None,
            present_spacing,
            burst_interval: OUTPUT_INTERVAL,
            waiting_for_echo: false,
            terminal_pending: false,
            consecutive: 0,
            deadline: None,
        }
    }

    pub(crate) fn request(&mut self, now: Instant) -> bool {
        if std::mem::take(&mut self.waiting_for_echo) && self.present_spacing.is_zero() {
            // Show interactive feedback even in the middle of a busy stream.
            self.deadline = None;
            self.last_output = None;
            self.consecutive = 0;
            return true;
        }
        let follows_output = self
            .last_output
            .replace(now)
            .is_some_and(|last_output| now < last_output + OUTPUT_INTERVAL);
        self.consecutive = if follows_output {
            self.consecutive.saturating_add(1)
        } else {
            1
        };
        let burst_deadline = self
            .last_draw
            .map(|draw| draw + self.burst_interval)
            .filter(|due| self.consecutive >= BURST_THRESHOLD && now < *due);
        let spacing_deadline = self
            .last_present
            .map(|presented| presented + self.present_spacing)
            .filter(|due| now < *due);
        self.deadline = burst_deadline.max(spacing_deadline);
        self.deadline.is_none()
    }

    pub(crate) fn take_due(&mut self, now: Instant) -> bool {
        if self.deadline.is_some_and(|due| due <= now) {
            self.deadline = None;
            self.waiting_for_echo = false;
            return true;
        }
        false
    }

    pub(crate) fn begin_draw(&mut self, now: Instant) {
        self.last_draw = Some(now);
        self.deadline = None;
        self.waiting_for_echo = false;
    }

    pub(crate) fn presented(&mut self, now: Instant) {
        self.last_present = Some(now);
        self.terminal_pending = false;
    }

    pub(crate) fn wait_for_echo(&mut self, now: Instant) {
        if self.present_spacing.is_zero() {
            let due = now + ECHO_WAIT;
            self.deadline = Some(self.deadline.map_or(due, |pending| pending.min(due)));
            self.waiting_for_echo = true;
        } else if self.deadline.is_none() {
            self.deadline = Some(now + ECHO_WAIT);
            self.waiting_for_echo = true;
        }
    }

    pub(crate) fn waiting_for_echo(&self) -> bool {
        self.waiting_for_echo
    }

    pub(crate) fn mark_terminal_change(&mut self) {
        self.terminal_pending = true;
    }

    pub(crate) fn wait_for_terminal_order(&mut self, now: Instant) -> bool {
        let due = self
            .last_present
            .map(|presented| presented + self.present_spacing)
            .filter(|due| self.terminal_pending && now < *due);
        if let Some(due) = due {
            self.deadline = self.deadline.max(Some(due));
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::dpi::{PhysicalPosition, PhysicalSize};

    const TEST_SPACING: Duration = Duration::from_micros(17_500);

    #[test]
    fn monitor_moves_defer_the_cached_query_until_after_event_delivery() {
        let mut monitor = OutputMonitor::new(true);
        let mut output = None;
        monitor.configured(true, || Some(60_000), &mut output);
        let start = Instant::now();
        output.as_mut().unwrap().wait_for_echo(start);

        monitor.window_event(&WindowEvent::Resized(PhysicalSize::new(100, 100)));
        assert!(!monitor.refresh(
            || panic!("unrelated event queried the monitor"),
            &mut output
        ));
        monitor.window_event(&WindowEvent::Moved(PhysicalPosition::new(2300, 0)));
        assert_eq!(output.as_ref().unwrap().deadline, Some(start + ECHO_WAIT));
        assert!(monitor.refresh(|| Some(120_000), &mut output));
        assert!(output.is_none());
        assert!(!monitor.refresh(|| panic!("move consumed twice"), &mut output));

        monitor.window_event(&WindowEvent::Moved(PhysicalPosition::new(20, 0)));
        assert!(!monitor.refresh(|| Some(59_938), &mut output));
        let output = output.unwrap();
        assert_eq!(
            output.present_spacing,
            monitor_period(59_938) + Duration::from_micros(500)
        );
        assert!(output.deadline.is_none());
    }

    #[test]
    fn stationary_output_change_releases_the_existing_deadline() {
        let mut monitor = OutputMonitor::new(true);
        let mut output = None;
        monitor.configured(true, || Some(60_000), &mut output);
        let now = Instant::now();
        output.as_mut().unwrap().wait_for_echo(now);

        monitor.window_event(&WindowEvent::NativeMonitorChanged);
        assert!(monitor.refresh(|| Some(120_000), &mut output));
        assert!(output.is_none());

        monitor.window_event(&WindowEvent::NativeMonitorChanged);
        assert!(!monitor.refresh(|| Some(60_000), &mut output));
        assert!(output.unwrap().deadline.is_none());
    }

    #[test]
    fn unknown_stationary_refresh_also_releases_a_queued_redraw() {
        let mut monitor = OutputMonitor::new(true);
        let mut output = None;
        monitor.configured(true, || Some(60_000), &mut output);
        output.as_mut().unwrap().wait_for_echo(Instant::now());

        monitor.window_event(&WindowEvent::NativeMonitorChanged);
        assert!(monitor.refresh(|| None, &mut output));
        assert!(output.is_none());
    }

    #[test]
    fn missing_display_or_swapchain_proof_stays_on_normal_redraw() {
        let mut monitor = OutputMonitor::new(true);
        let mut output = None;
        monitor.configured(
            false,
            || panic!("no FIFO proof queried the monitor"),
            &mut output,
        );
        assert!(output.is_none());
        monitor.configured(true, || None, &mut output);
        assert!(output.is_none());

        let mut native_xorg = OutputMonitor::new(false);
        native_xorg.configured(
            true,
            || panic!("Xorg queried the monitor policy"),
            &mut output,
        );
        assert!(output.is_none());
    }

    #[test]
    fn expensive_frames_coalesce_only_after_confirmation_and_recover() {
        let mut monitor = OutputMonitor::new(false);
        let mut output = None;
        let now = Instant::now();
        let slow = 2 * ECHO_WAIT;
        let cheap = ECHO_WAIT / 2;
        for cost in [slow, cheap, slow] {
            monitor.presented(now - cost, now, &mut output);
            assert!(output.is_none());
        }
        monitor.presented(now - slow, now, &mut output);
        let active = output.as_mut().unwrap();
        assert_eq!(active.present_spacing, Duration::ZERO);
        active.begin_draw(now);
        monitor.presented(now, now + cheap, &mut output);
        let active = output.as_mut().unwrap();
        assert!(active.request(now + cheap));
        active.mark_terminal_change();
        assert!(!active.wait_for_terminal_order(now + cheap));
        active.begin_draw(now + cheap);
        monitor.presented(now + cheap, now + 2 * cheap, &mut output);
        assert!(output.is_none());
    }

    #[test]
    fn burst_budget_recovers_without_waiting_for_two_sub_four_ms_frames() {
        let mut monitor = OutputMonitor::new(false);
        let mut output = None;
        let now = Instant::now();
        let ms = Duration::from_millis;
        monitor.presented(now - ms(20), now, &mut output);
        for (cost, expected) in [
            (20, OUTPUT_INTERVAL),
            (6, OUTPUT_INTERVAL),
            (5, ms(12)),
            (5, ms(10)),
            (9, ms(18)),
            (35, OUTPUT_INTERVAL),
        ] {
            monitor.presented(now - ms(cost), now, &mut output);
            let active = output.as_mut().unwrap();
            active.begin_draw(now);
            for _ in 0..BURST_THRESHOLD {
                let _ = active.request(now);
            }
            assert_eq!(active.deadline, Some(now + expected));
            assert!(!active.take_due(now + expected - Duration::from_micros(1)));
            assert!(active.take_due(now + expected));
        }
        for cost in [3, 3] {
            monitor.presented(now - ms(cost), now, &mut output);
        }
        assert!(output.is_none());
    }

    #[test]
    fn measured_cost_never_overrides_xwayland_fifo_or_crosses_configuration() {
        let mut monitor = OutputMonitor::new(true);
        let mut output = None;
        let now = Instant::now();
        let slow = 3 * ECHO_WAIT;
        monitor.presented(now - slow, now, &mut output);
        monitor.configured(false, || None, &mut output);
        monitor.presented(now - slow, now, &mut output);
        assert!(output.is_none());
        monitor.configured(true, || Some(60_000), &mut output);
        for cost in [slow, slow, Duration::ZERO, Duration::ZERO] {
            monitor.presented(now - cost, now, &mut output);
            assert!(output.as_ref().unwrap().present_spacing > Duration::ZERO);
            assert_eq!(output.as_ref().unwrap().burst_interval, OUTPUT_INTERVAL);
        }
        monitor.configured(true, || None, &mut output);
        for _ in 0..2 {
            monitor.presented(now - slow, now, &mut output);
            assert!(output.is_none());
        }
    }

    #[test]
    fn typing_interrupts_a_slow_burst_and_no_echo_has_one_bounded_redraw() {
        let mut output = TerminalOutput::new(Duration::ZERO);
        let now = Instant::now();
        output.begin_draw(now);
        assert!(output.request(now));
        assert!(output.request(now));
        assert!(!output.request(now));
        assert_eq!(output.deadline, Some(now + OUTPUT_INTERVAL));
        output.wait_for_echo(now);
        output.wait_for_echo(now + ECHO_WAIT / 2);
        assert_eq!(output.deadline, Some(now + ECHO_WAIT));
        assert!(output.request(now + ECHO_WAIT / 2));
        assert!(output.deadline.is_none());
        assert!(!output.waiting_for_echo());
        output.wait_for_echo(now + ECHO_WAIT);
        assert!(!output.take_due(now + ECHO_WAIT));
        assert!(output.take_due(now + 2 * ECHO_WAIT));
        assert!(!output.take_due(now + 2 * ECHO_WAIT));
    }

    #[test]
    fn eligible_monitor_rate_changes_keep_terminal_ordering_state() {
        let mut monitor = OutputMonitor::new(true);
        let mut output = None;
        monitor.configured(true, || Some(64_000), &mut output);
        let start = Instant::now();
        output.as_mut().unwrap().presented(start);
        output.as_mut().unwrap().mark_terminal_change();
        monitor.window_event(&WindowEvent::Moved(PhysicalPosition::new(2300, 0)));
        assert!(!monitor.refresh(|| Some(56_000), &mut output));
        let mut output = output.unwrap();
        assert!(output.wait_for_terminal_order(start + Duration::from_micros(17_000)));
        assert!(!output.wait_for_terminal_order(start + Duration::from_millis(19)));
    }

    #[test]
    fn redraw_is_the_default_and_opt_out_is_scoped_to_one_update() {
        assert_eq!(measure(|| ()).1, Intent::Immediate);
        assert_eq!(measure(unchanged).1, Intent::Unchanged);
        assert_eq!(measure(terminal_output).1, Intent::TerminalOutput);
        assert_eq!(measure(|| ()).1, Intent::Immediate);
    }

    #[test]
    fn a_mixed_batch_keeps_the_normal_update_redraw() {
        let updates = [
            measure(terminal_output).1,
            measure(|| ()).1,
            measure(unchanged).1,
        ];
        assert_eq!(updates.into_iter().max(), Some(Intent::Immediate));
    }

    #[test]
    fn repeat_output_keeps_one_deadline_and_flushes_once() {
        let start = Instant::now();
        let mut output = TerminalOutput::new(TEST_SPACING);
        assert!(output.request(start));
        output.begin_draw(start);
        assert!(output.request(start + Duration::from_millis(2)));
        assert!(!output.request(start + Duration::from_millis(15)));
        let due = start + OUTPUT_INTERVAL;
        assert_eq!(output.deadline, Some(due));
        assert!(output.take_due(due));
        assert!(!output.take_due(due));
    }

    #[test]
    fn urgent_draw_consumes_only_its_own_window_deadline() {
        let start = Instant::now();
        let mut first_window = TerminalOutput::new(TEST_SPACING);
        let mut second_window = TerminalOutput::new(TEST_SPACING);
        for window in [&mut first_window, &mut second_window] {
            assert!(window.request(start));
            window.begin_draw(start);
            assert!(window.request(start));
            assert!(!window.request(start));
        }
        first_window.begin_draw(start + Duration::from_millis(15));
        let due = start + OUTPUT_INTERVAL;
        assert!(!first_window.take_due(due));
        assert!(second_window.take_due(due));
    }

    #[test]
    fn isolated_output_after_a_recent_input_draw_is_immediate() {
        let start = Instant::now();
        let mut output = TerminalOutput::new(TEST_SPACING);
        assert!(output.request(start));
        let recent_draw = start + OUTPUT_INTERVAL * 2;
        output.begin_draw(recent_draw);
        assert!(output.request(recent_draw + Duration::from_millis(1)));
        assert_eq!(output.deadline, None);
    }

    #[test]
    fn confirmed_burst_leaves_two_sparse_chunks_immediate() {
        let start = Instant::now();
        let mut output = TerminalOutput::new(TEST_SPACING);
        assert!(output.request(start));
        output.begin_draw(start);
        assert!(output.request(start + Duration::from_millis(2)));
        assert!(!output.request(start + Duration::from_millis(3)));
        assert!(output.take_due(start + OUTPUT_INTERVAL));
        assert!(output.request(start + OUTPUT_INTERVAL * 2));
        assert!(output.request(start + OUTPUT_INTERVAL * 2));
    }

    #[test]
    fn sparse_output_after_successful_present_gets_one_spacing_deadline() {
        let start = Instant::now();
        let mut output = TerminalOutput::new(TEST_SPACING);
        output.begin_draw(start);
        output.presented(start + Duration::from_millis(6));
        assert!(!output.request(start + Duration::from_millis(7)));
        let deadline = start + Duration::from_millis(6) + TEST_SPACING;
        assert_eq!(output.deadline, Some(deadline));
        assert!(!output.take_due(deadline - Duration::from_millis(1)));
        assert!(output.take_due(deadline));
        assert!(!output.take_due(deadline));
    }

    #[test]
    fn spacing_uses_successful_completion_and_leaves_urgent_draws_eligible() {
        let start = Instant::now();
        let mut output = TerminalOutput::new(TEST_SPACING);
        output.begin_draw(start);
        assert!(output.request(start + Duration::from_millis(1)));
        output.presented(start + Duration::from_millis(2));
        assert!(!output.request(start + Duration::from_millis(3)));
        output.begin_draw(start + Duration::from_millis(4));
        assert_eq!(output.deadline, None);
    }

    #[test]
    fn accepted_echo_hint_is_local_and_urgent_work_can_reject_it() {
        let (_, intent, _) = measure(|| {
            note_echo_key(true);
            apply_echo_hint(true);
        });
        assert_eq!(intent, Intent::AwaitEcho);
        assert_eq!(measure(|| apply_echo_hint(true)).1, Intent::Immediate);
        let (_, intent, _) = measure(|| {
            note_echo_key(false);
            apply_echo_hint(false);
        });
        assert_eq!(intent, Intent::Immediate);
    }

    #[test]
    fn repeated_keys_do_not_extend_wait_and_output_can_replace_the_paint() {
        let start = Instant::now();
        let mut output = TerminalOutput::new(TEST_SPACING);
        output.wait_for_echo(start);
        output.wait_for_echo(start + Duration::from_millis(1));
        assert_eq!(output.deadline, Some(start + ECHO_WAIT));
        assert!(output.waiting_for_echo());
        assert!(output.request(start + Duration::from_millis(2)));
        assert!(!output.waiting_for_echo());
        assert!(!output.take_due(start + ECHO_WAIT));

        output.wait_for_echo(start);
        assert!(output.take_due(start + ECHO_WAIT));
        assert!(!output.waiting_for_echo());
    }

    #[test]
    fn actual_paint_holds_changed_terminal_data_across_an_unrelated_request() {
        let start = Instant::now();
        let mut output = TerminalOutput::new(TEST_SPACING);
        output.presented(start);
        assert!(!output.wait_for_terminal_order(start + Duration::from_millis(1)));
        output.mark_terminal_change();
        assert!(output.wait_for_terminal_order(start + Duration::from_millis(2)));
        assert!(!output.wait_for_terminal_order(start + TEST_SPACING));
        output.begin_draw(start + TEST_SPACING);
        output.presented(start + TEST_SPACING);
        assert!(!output.wait_for_terminal_order(start + TEST_SPACING * 2));
    }
}
