//! Optional paint control for application updates.

use crate::core::time::{Duration, Instant};
use std::cell::Cell;
use winit::event::WindowEvent;

thread_local! {
    static INTENT: Cell<Intent> = const { Cell::new(Intent::Immediate) };
    static KEY_PAINT_HINT: Cell<Option<Intent>> = const { Cell::new(None) };
    static TERMINAL_CHANGED: Cell<bool> = const { Cell::new(false) };
    static ALTERNATE_LAYOUT: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Intent {
    Unchanged,
    EchoRelease,
    EchoOnly,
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
    apply_echo_paint(eligible, false);
}

/// A confirmed unchanged frame needs no speculative paint on a key or its
/// release. The next PTY output still gets interactive scheduling priority.
pub fn apply_echo_paint(eligible: bool, unchanged_frame: bool) {
    if let Some(hint) = KEY_PAINT_HINT.get() {
        INTENT.set(match (eligible, unchanged_frame, hint) {
            (false, _, _) => {
                // The outer WindowKey update must not undo a nested Key
                // update's decision to show a local change immediately.
                KEY_PAINT_HINT.set(None);
                Intent::Immediate
            }
            (true, true, Intent::AwaitEcho) => Intent::EchoOnly,
            (true, true, Intent::EchoRelease) => Intent::Unchanged,
            _ => hint,
        });
    }
}

/// Mark visible terminal content independently of the redraw request source.
pub fn terminal_changed() {
    TERMINAL_CHANGED.set(true);
}

/// Allow layout sharing only for this update of the same active alternate screen.
pub fn set_alternate_layout(eligible: bool) {
    ALTERNATE_LAYOUT.set(eligible);
}

pub(crate) fn measure_layout<T>(update: impl FnOnce() -> T) -> (T, Intent, bool, bool) {
    let previous = ALTERNATE_LAYOUT.replace(false);
    let ((result, release), intent, changed) = measure(|| {
        let result = update();
        (result, KEY_PAINT_HINT.get() == Some(Intent::EchoRelease))
    });
    let share = ALTERNATE_LAYOUT.replace(previous)
        && match intent {
            Intent::Unchanged => release && !changed,
            Intent::EchoOnly => !changed,
            Intent::TerminalOutput => changed,
            _ => false,
        };
    (result, intent, changed, share)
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

/// Opt-in correlation with an external pixel probe. Never record positions,
/// input contents or window titles. Wall time is diagnostic only and never
/// participates in the monotonic redraw deadlines.
#[inline]
pub(crate) fn trace_stage(id: crate::core::window::Id, stage: &'static str) {
    log::trace!(
        target: "iced_winit::timeline",
        "stage={stage} id={id:?} unix_us={}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros()
    );
}

/// Let an expensive surface apply the final drag position before painting.
/// The press may belong to an earlier batch. A new press starts another
/// gesture, so a hover preceding a stationary click does not count.
pub(crate) fn has_pending_window_update(
    id: crate::core::window::Id,
    slow: bool,
    events: &[crate::QueuedEvent],
) -> bool {
    use crate::core::{Event, keyboard, mouse, window};

    let mut moved = false;
    for (target, event, ..) in events {
        if *target != id {
            continue;
        }
        match event {
            Event::Window(window::Event::Resized(_))
            | Event::Keyboard(keyboard::Event::KeyPressed { .. }) => return true,
            Event::Mouse(mouse::Event::CursorMoved { .. }) if slow => moved = true,
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
            | Event::Window(window::Event::Unfocused) => moved = false,
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) if moved => {
                return true;
            }
            _ => {}
        }
    }
    false
}

// X11 delivers redraws before AboutToWait, which is where queued widget
// events and program messages are applied. Give the update the first chance
// to request a fresh frame. A quiet subscription or a continuing drag must
// not lose the original redraw or move its deadline forward.
#[derive(Default)]
pub(crate) enum PendingUpdate {
    #[default]
    Idle,
    Waiting(Instant),
    Ready,
}

impl PendingUpdate {
    pub(crate) fn defer(&mut self, now: Instant, pending: bool) -> bool {
        if pending {
            match self {
                Self::Idle => {
                    *self = Self::Waiting(now + ECHO_WAIT);
                    return true;
                }
                Self::Waiting(due) if now < *due => return true,
                _ => {}
            }
        }
        *self = Self::Idle;
        false
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Waiting(due) => Some(*due),
            _ => None,
        }
    }

    pub(crate) fn take_due(&mut self, now: Instant) -> bool {
        if self.deadline().is_some_and(|due| now >= due) {
            *self = Self::Ready;
            return true;
        }
        false
    }
}

#[test]
fn pending_update_wakes_early_when_the_fresh_frame_arrives() {
    let mut gate = PendingUpdate::default();
    let now = Instant::now();
    assert!(!gate.defer(now, false));
    assert!(gate.defer(now, true));
    assert!(!gate.defer(now, false));
    assert_eq!(gate.deadline(), None);
    assert!(!gate.take_due(now + ECHO_WAIT));
}

#[test]
fn continuous_input_cannot_postpone_a_deferred_redraw() {
    let mut gate = PendingUpdate::default();
    let now = Instant::now();
    assert!(gate.defer(now, true));
    assert!(gate.defer(now + ECHO_WAIT / 2, true));
    assert_eq!(gate.deadline(), Some(now + ECHO_WAIT));
    assert!(!gate.take_due(now));
    assert!(gate.take_due(now + ECHO_WAIT));
    assert!(!gate.take_due(now + ECHO_WAIT));
    assert!(!gate.defer(now + ECHO_WAIT, true));
    assert!(gate.defer(now + ECHO_WAIT, true));
    assert!(!gate.defer(now + ECHO_WAIT * 2, true));
}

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

    fn spacing_deadline(&self, now: Instant) -> Option<Instant> {
        self.last_present
            .map(|presented| presented + self.present_spacing)
            .filter(|due| now < *due)
    }

    pub(crate) fn request(&mut self, now: Instant) -> bool {
        let spacing_deadline = self.spacing_deadline(now);
        if self.waiting_for_echo {
            // A key interrupts output throttling, never FIFO ordering. Keep
            // its priority through every fragment up to the eligible frame.
            self.deadline = spacing_deadline;
            self.waiting_for_echo = spacing_deadline.is_some();
            self.last_output = None;
            self.consecutive = 0;
            return self.deadline.is_none();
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
        let due = now + ECHO_WAIT;
        self.deadline = Some(self.deadline.map_or(due, |pending| pending.min(due)));
        if self.terminal_pending {
            self.deadline = self.deadline.max(self.spacing_deadline(now));
        }
        self.waiting_for_echo = true;
    }

    pub(crate) fn prioritize_echo(&mut self, now: Instant) {
        if self.deadline.is_some() {
            // Do not lose a previous update's paint if this key never echoes.
            self.wait_for_echo(now);
        } else {
            // No local content changed. A draw or the next output clears
            // this bit, including after an application that disables echo.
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
        let due = self.spacing_deadline(now).filter(|_| self.terminal_pending);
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
    fn pending_drag_requires_ordered_motion_and_left_release_in_one_slow_window() {
        use crate::core::{Event, Point, mouse, window};

        let a = window::Id::unique();
        let b = window::Id::unique();
        let queued = |id, event| (id, Event::Mouse(event), None, None);
        let moved = |id| {
            queued(
                id,
                mouse::Event::CursorMoved {
                    position: Point::new(1082.0, 758.0),
                },
            )
        };
        let down = |id| queued(id, mouse::Event::ButtonPressed(mouse::Button::Left));
        let up = |id| queued(id, mouse::Event::ButtonReleased(mouse::Button::Left));
        let right = queued(a, mouse::Event::ButtonReleased(mouse::Button::Right));
        let blur = Event::Window(window::Event::Unfocused);
        let pending = |events: &[crate::QueuedEvent]| has_pending_window_update(a, true, events);

        assert!(pending(&[moved(a), up(a)]));
        assert!(pending(&[down(a), moved(a), down(b), up(a)]));
        assert!(!has_pending_window_update(a, false, &[moved(a), up(a)]));
        assert!(!pending(&[moved(b), up(a)]));
        assert!(!pending(&[moved(a), up(b)]));
        assert!(!pending(&[up(a), moved(a)]));
        assert!(!pending(&[moved(a), down(a), up(a)]));
        assert!(!pending(&[moved(a), (a, blur, None, None), up(a)]));
        assert!(!pending(&[moved(a), right]));
        assert!(!pending(&[moved(a)]));
        assert!(!pending(&[up(a)]));
    }

    #[test]
    fn pending_resize_and_key_press_remain_window_scoped_on_either_surface() {
        use crate::core::{Event, Size, keyboard, window};

        let a = window::Id::unique();
        let b = window::Id::unique();
        let key = keyboard::Event::KeyPressed {
            key: keyboard::Key::Named(keyboard::key::Named::Enter),
            modified_key: keyboard::Key::Named(keyboard::key::Named::Enter),
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Enter),
            location: keyboard::Location::Standard,
            modifiers: keyboard::Modifiers::empty(),
            text: None,
            repeat: false,
        };
        let resize = window::Event::Resized(Size::new(600.0, 400.0));
        for event in [Event::Window(resize), Event::Keyboard(key)] {
            let events = [(a, event, None, None)];
            for slow in [false, true] {
                assert!(has_pending_window_update(a, slow, &events));
                assert!(!has_pending_window_update(b, slow, &events));
            }
        }
    }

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
    fn echo_interrupts_a_fifo_burst_but_respects_the_last_successful_present() {
        let now = Instant::now();
        let mut output = TerminalOutput::new(TEST_SPACING);
        output.begin_draw(now);
        let presented = now + Duration::from_millis(2);
        output.presented(presented);
        output.mark_terminal_change();
        for _ in 0..BURST_THRESHOLD {
            assert!(!output.request(presented));
        }
        assert_eq!(output.deadline, Some(now + OUTPUT_INTERVAL));
        output.wait_for_echo(presented + Duration::from_millis(1));
        assert!(!output.request(presented + Duration::from_millis(2)));
        let due = presented + TEST_SPACING;
        assert_eq!(output.deadline, Some(due));
        // More fragments of the same redraw cannot postpone this key.
        for _ in 0..BURST_THRESHOLD {
            assert!(!output.request(presented + Duration::from_millis(3)));
        }
        assert!(!output.take_due(due - Duration::from_micros(1)));
        assert!(output.take_due(due));
        assert!(!output.take_due(due));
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
    fn alternate_layout_permission_is_local_and_never_changes_paint_priority() {
        for pressed in [true, false] {
            let key = |alternate, stable| {
                measure_layout(|| {
                    note_echo_key(pressed);
                    apply_echo_paint(true, stable);
                    set_alternate_layout(alternate);
                })
            };
            let primary = key(false, true);
            let alternate = key(true, true);
            assert_eq!(primary.1, alternate.1);
            assert!(!primary.3);
            assert!(alternate.3);
            assert!(!key(true, false).3);
        }
        let output = |alternate| {
            measure_layout(|| {
                terminal_output();
                terminal_changed();
                set_alternate_layout(alternate);
            })
        };
        assert_eq!(output(true), ((), Intent::TerminalOutput, true, true));
        assert_eq!(output(false), ((), Intent::TerminalOutput, true, false));
        assert!(
            !measure_layout(|| {
                terminal_changed();
                terminal_output();
            })
            .3
        );
        assert!(
            !measure_layout(|| {
                set_alternate_layout(true);
                unchanged();
            })
            .3
        );
        assert!(
            !measure_layout(|| {
                set_alternate_layout(true);
                terminal_changed();
                terminal_output();
                set_alternate_layout(false);
            })
            .3
        );
    }

    #[test]
    fn stable_pty_key_needs_neither_an_empty_frame_nor_a_release_paint() {
        let hint = |pressed, eligible, stable| {
            measure(|| {
                note_echo_key(pressed);
                apply_echo_paint(eligible, stable);
            })
            .1
        };
        assert_eq!(hint(true, true, true), Intent::EchoOnly);
        assert_eq!(hint(false, true, true), Intent::Unchanged);
        assert_eq!(hint(true, true, false), Intent::AwaitEcho);
        assert_eq!(hint(false, true, false), Intent::EchoRelease);
        for pressed in [true, false] {
            assert_eq!(hint(pressed, false, true), Intent::Immediate);
        }
        let (_, nested, _) = measure(|| {
            note_echo_key(true);
            apply_echo_paint(false, true);
            apply_echo_paint(true, true);
        });
        assert_eq!(nested, Intent::Immediate);
        assert_eq!(
            measure(|| apply_echo_paint(true, true)).1,
            Intent::Immediate
        );
        assert_eq!(
            Intent::EchoOnly.max(Intent::TerminalOutput),
            Intent::TerminalOutput
        );
        assert_eq!(Intent::EchoOnly.max(Intent::Immediate), Intent::Immediate);

        let start = Instant::now();
        let mut output = TerminalOutput::new(Duration::ZERO);
        output.begin_draw(start);
        output.prioritize_echo(start);
        // No speculative wake for a TUI that intentionally does not echo.
        assert_eq!(output.deadline, None);
        assert!(!output.take_due(start + 2 * ECHO_WAIT));
        assert!(output.request(start + 3 * ECHO_WAIT));
        assert!(!output.waiting_for_echo());
    }

    #[test]
    fn stable_shell_paints_the_echo_even_if_key_release_is_in_another_batch() {
        let start = Instant::now();
        for release_first in [false, true] {
            let mut output = TerminalOutput::new(Duration::ZERO);
            let intent = |pressed| {
                measure(|| {
                    note_echo_key(pressed);
                    apply_echo_paint(true, true);
                })
                .1
            };
            assert_eq!(intent(true), Intent::EchoOnly);
            output.prioritize_echo(start);
            if release_first {
                assert_eq!(intent(false), Intent::Unchanged);
            }
            let echo = start + 2 * ECHO_WAIT;
            assert!(!output.take_due(echo));
            output.mark_terminal_change();
            assert!(output.request(echo));
            assert!(!output.wait_for_terminal_order(echo));
            output.begin_draw(echo);
            output.presented(echo);
            if !release_first {
                assert_eq!(intent(false), Intent::Unchanged);
            }
            assert_eq!(output.deadline, None);
            assert!(!output.waiting_for_echo());
        }
    }

    #[test]
    fn a_silent_fullscreen_key_preserves_pending_output_and_does_not_extend_its_deadline() {
        let start = Instant::now();
        let mut output = TerminalOutput::new(Duration::ZERO);
        output.begin_draw(start);
        for _ in 0..BURST_THRESHOLD {
            let _ = output.request(start);
        }
        assert_eq!(output.deadline, Some(start + OUTPUT_INTERVAL));
        output.prioritize_echo(start);
        output.prioritize_echo(start + ECHO_WAIT / 2);
        assert_eq!(output.deadline, Some(start + ECHO_WAIT));
        assert!(output.take_due(start + ECHO_WAIT));
        assert!(!output.take_due(start + OUTPUT_INTERVAL));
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
