//! Window-scoped physical Enter ownership before Iced drops synthetic events.
use iced::window::Id;
use iced_winit::winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use iced_winit::winit::{
    event::WindowEvent,
    keyboard::{Key, KeyCode, NamedKey, PhysicalKey},
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

pub(crate) type SharedOwnership = Arc<parking_lot::Mutex<NativeEnterOwnership>>;

pub(crate) fn install() -> SharedOwnership {
    let state = Arc::new(parking_lot::Mutex::new(NativeEnterOwnership::default()));
    let observer = Arc::clone(&state);
    assert!(
        iced_winit::native_events::install(move |id, event| {
            match event {
                WindowEvent::CloseRequested => {
                    crate::close_diagnostics::record(true, || "native_close_requested".into())
                }
                WindowEvent::CursorMoved { position, .. } => {
                    crate::close_diagnostics::record(false, || {
                        format!("native_cursor_moved x={} y={}", position.x, position.y)
                    });
                }
                WindowEvent::CursorLeft { .. } => {
                    crate::close_diagnostics::record(false, || "native_cursor_left".into());
                }
                WindowEvent::Focused(focused) => {
                    crate::close_diagnostics::record(false, || format!("native_focused={focused}"));
                }
                WindowEvent::MouseInput {
                    state,
                    button: iced_winit::winit::event::MouseButton::Left,
                    ..
                } => {
                    crate::close_diagnostics::record(false, || {
                        format!("native_left_button state={state:?}")
                    });
                }
                _ => {}
            }
            observer.lock().observe(id, event)
        }),
        "native keyboard observer already installed"
    );
    state
}

#[derive(Default)]
pub(crate) struct NativeEnterOwnership {
    windows: HashMap<Id, WindowEnterState>,
    focused: Option<Id>,
}

impl NativeEnterOwnership {
    /// Native observation precedes Iced's captured text-input Escape delivery.
    pub(crate) fn ime_composing(&self) -> bool {
        self.focused
            .and_then(|id| self.windows.get(&id))
            .is_some_and(|window| window.ime.composing)
    }

    pub(crate) fn set_codex_open(&mut self, owner: Option<Id>, open: bool) {
        if let Some(id) = owner.or(self.focused) {
            let state = self.windows.entry(id).or_default();
            // Keep held keys claimed when closing the IDE so repeats do not
            // leak into the newly visible terminal.
            state.codex_open = open;
            state.ime.cancel_pending = false;
        }
    }

    pub(crate) fn claim_held(&mut self) {
        if let Some(state) = self.focused.and_then(|id| self.windows.get_mut(&id)) {
            state.native.claim_pressed();
        }
    }

    pub(crate) fn claim_pressed(&mut self) {
        // A queued click can be delivered after focus left Frost's sole window.
        let target = self
            .focused
            .or_else(|| (self.windows.len() == 1).then(|| *self.windows.keys().next().unwrap()));
        if let Some(state) = target.and_then(|id| self.windows.get_mut(&id)) {
            state.claim_pressed();
        }
    }

    pub(crate) fn acknowledge_captured(&mut self, id: Id, event: &iced::keyboard::Event) -> bool {
        if self.acknowledge(id, event) {
            // This older delivery was already claimed. Claiming again could
            // absorb a fresh press appended after its real physical release.
            return true;
        }
        // Text input may report captured keystrokes from the same native
        // batch before delivering its next Enter to the subscription.
        if matches!(
            event,
            iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Enter),
                ..
            }
        ) {
            self.claim_pressed();
        }
        false
    }

    pub(crate) fn acknowledge(&mut self, id: Id, event: &iced::keyboard::Event) -> bool {
        let iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Enter),
            physical_key,
            ..
        } = event
        else {
            return false;
        };
        let Some(state) = self.windows.get_mut(&id) else {
            return false;
        };
        let Some(key) = state
            .pending
            .keys()
            .copied()
            .find(|key| iced_winit::conversion::physical_key(*key) == *physical_key)
        else {
            return false;
        };
        state.acknowledge(key)
    }

    fn observe(&mut self, id: Id, event: &WindowEvent) -> bool {
        match event {
            WindowEvent::Focused(true) => self.focused = Some(id),
            WindowEvent::Focused(false) if self.focused == Some(id) => {
                self.focused = None;
                if let Some(state) = self.windows.get_mut(&id) {
                    state.ime = ImeReturn::default();
                }
            }
            WindowEvent::Ime(event) => self.windows.entry(id).or_default().ime.observe(event),
            WindowEvent::Destroyed => {
                self.windows.remove(&id);
                if self.focused == Some(id) {
                    self.focused = None;
                }
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                if event.state.is_pressed() {
                    self.focused = Some(id);
                }
                return self.windows.entry(id).or_default().filter_key(
                    event.physical_key,
                    &event.key_without_modifiers(),
                    event.state.is_pressed(),
                    *is_synthetic,
                    event.repeat,
                );
            }
            _ => {}
        }
        false
    }
}

#[derive(Default)]
struct WindowEnterState {
    codex_open: bool,
    codex_held: HashSet<PhysicalKey>,
    native: EnterState,
    ime: ImeReturn,
    pending: HashMap<PhysicalKey, usize>,
    pending_owned: HashMap<PhysicalKey, usize>,
}

#[derive(Default)]
struct ImeReturn {
    composing: bool,
    confirmation_pending: bool,
    cancel_pending: bool,
}

impl ImeReturn {
    fn observe(&mut self, event: &iced_winit::winit::event::Ime) {
        use iced_winit::winit::event::Ime;
        match event {
            Ime::Preedit(text, _) => {
                // Empty preedit may precede the Escape that cancelled a candidate.
                self.cancel_pending = text.is_empty() && (self.composing || self.cancel_pending);
                self.composing = !text.is_empty();
                self.confirmation_pending |= self.composing;
            }
            Ime::Commit(_) => {
                self.cancel_pending = false;
                self.composing = false;
                self.confirmation_pending = true;
            }
            Ime::CommitFromConsumedKey(_) => {
                self.cancel_pending = false;
                // Winit's X11 lookup never also delivers its originating
                // event as keyboard input. Any separately held Return still
                // belongs to EnterState until its real release.
                self.composing = false;
                self.confirmation_pending = false;
            }
            // A backend can disable IME after committing but before delivering
            // the confirming key. Keep that Return owned until release.
            Ime::Disabled => self.composing = false,
            Ime::Enabled => self.cancel_pending = false,
        }
    }

    fn key(&mut self, pressed: bool, enter: bool) -> bool {
        if enter {
            if pressed {
                return self.composing || self.confirmation_pending;
            }
            self.confirmation_pending = false;
        } else if pressed {
            self.confirmation_pending = false;
        }
        false
    }
}

impl WindowEnterState {
    fn filter_key(
        &mut self,
        key: PhysicalKey,
        logical: &Key,
        pressed: bool,
        synthetic: bool,
        repeat: bool,
    ) -> bool {
        let logical_enter = matches!(logical, Key::Named(NamedKey::Enter));
        let is_enter = logical_enter
            || matches!(
                key,
                PhysicalKey::Code(KeyCode::Enter | KeyCode::NumpadEnter)
            );
        let codex_owned = self.claim_codex_key(key, logical, pressed, synthetic, repeat);
        let consumed = self.native.transition(key, pressed, synthetic, is_enter);
        // This observer runs before Iced dispatches widget messages.
        // Subscription-level suppression arrives too late to stop a
        // composer custom binding from submitting on candidate Return.
        if self.ime.key(pressed, is_enter) && !synthetic {
            self.native.claim_pressed();
            return true;
        }
        // Iced delivers widget messages before subscription key messages.
        // Keep a count until each forwarded Enter press is acknowledged,
        // even if native key-up arrived before that delivery.
        if !synthetic && pressed && logical_enter && !consumed && !codex_owned {
            let pending = self.pending.entry(key).or_default();
            *pending = pending.saturating_add(1);
        }
        consumed || codex_owned
    }

    // Iced unfocuses a text editor on Escape, then sends that same press to
    // the application. Intercept candidate keys before either can happen.
    fn claim_codex_key(
        &mut self,
        key: PhysicalKey,
        logical: &Key,
        pressed: bool,
        synthetic: bool,
        repeat: bool,
    ) -> bool {
        let escape = matches!(logical, Key::Named(NamedKey::Escape));
        let cancelling = self.ime.cancel_pending;
        if !synthetic && (pressed || escape) {
            self.ime.cancel_pending = false;
        }
        if !pressed {
            if !synthetic {
                self.codex_held.remove(&key);
            }
            return false;
        }
        // X11 may report a fresh-looking press on refocus. Only a real
        // release permits another dismissal, even after a view transition.
        if self.codex_held.contains(&key) {
            return !synthetic;
        }
        // Some backends also deliver the key used to edit a candidate.
        // Iced would otherwise delete already committed text.
        let candidate_edit = self.ime.composing
            && matches!(logical, Key::Named(NamedKey::Backspace | NamedKey::Delete));
        if !self.codex_open || !(escape || candidate_edit) {
            return false;
        }
        self.codex_held.insert(key);
        !synthetic && (repeat || self.ime.composing || cancelling)
    }

    fn claim_pressed(&mut self) {
        self.native.claim_pressed();
        self.pending_owned
            .extend(self.pending.iter().map(|(key, count)| (*key, *count)));
    }

    fn acknowledge(&mut self, key: PhysicalKey) -> bool {
        let owned = if let Some(count) = self.pending_owned.get_mut(&key) {
            *count -= 1;
            if *count == 0 {
                self.pending_owned.remove(&key);
            }
            true
        } else {
            false
        };
        if let Some(count) = self.pending.get_mut(&key) {
            *count -= 1;
            if *count == 0 {
                self.pending.remove(&key);
                self.pending_owned.remove(&key);
            }
        }
        owned
    }
}

#[derive(Default)]
struct EnterState {
    pressed: HashSet<PhysicalKey>,
    owned: HashSet<PhysicalKey>,
}

impl EnterState {
    fn claim_pressed(&mut self) {
        self.owned.extend(self.pressed.iter().copied());
    }

    fn transition(
        &mut self,
        key: PhysicalKey,
        pressed: bool,
        synthetic: bool,
        is_enter: bool,
    ) -> bool {
        if synthetic {
            // A positive focus snapshot proves the key is currently held.
            // An emulated release does not prove it was physically released.
            if pressed && is_enter {
                self.pressed.insert(key);
                if !self.owned.is_empty() {
                    self.owned.insert(key);
                }
            }
            return false;
        }
        if !pressed {
            self.pressed.remove(&key);
            self.owned.remove(&key);
            return false;
        }
        if !is_enter && !self.pressed.contains(&key) {
            return false;
        }
        self.pressed.insert(key);
        if !self.owned.is_empty() {
            self.owned.insert(key);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_return_is_owned_before_widgets_until_its_physical_release() {
        use iced_winit::winit::event::Ime;
        let mut ime = ImeReturn::default();
        ime.observe(&Ime::Preedit("中文".into(), Some((0, 6))));
        assert!(ime.key(true, true));
        ime.observe(&Ime::Preedit(String::new(), None));
        ime.observe(&Ime::Commit("中文".into()));
        assert!(ime.key(true, true)); // A queued repeat still belongs to IME.
        assert!(!ime.key(false, true));
        assert!(!ime.key(true, true)); // A fresh explicit send can proceed.
    }

    #[test]
    fn commit_before_return_and_cancelled_composition_cannot_submit() {
        use iced_winit::winit::event::Ime;
        let mut ime = ImeReturn::default();
        ime.observe(&Ime::Commit("文".into()));
        ime.observe(&Ime::Disabled);
        assert!(ime.key(true, true));
        ime.key(false, true);
        ime.observe(&Ime::Preedit("文".into(), None));
        ime.observe(&Ime::Preedit(String::new(), None));
        assert!(ime.key(true, true));
        ime.key(false, true);
        assert!(!ime.key(true, true));
    }

    #[test]
    fn x11_consumed_commit_allows_fresh_return_without_unowning_a_held_key() {
        use iced_winit::winit::event::Ime;
        let mut ime = ImeReturn::default();
        ime.observe(&Ime::Preedit("你好".into(), Some((0, 6))));
        assert!(ime.key(true, true));
        ime.observe(&Ime::CommitFromConsumedKey("你好".into()));
        assert!(!ime.key(true, true)); // Space consumed by XIM, then a new Return.

        let mut state = WindowEnterState::default();
        state
            .ime
            .observe(&Ime::Preedit("你好".into(), Some((0, 6))));
        assert!(!state.native.transition(MAIN, true, false, true));
        assert!(state.ime.key(true, true));
        state.native.claim_pressed();
        state
            .ime
            .observe(&Ime::CommitFromConsumedKey("你好".into()));
        assert!(state.native.transition(MAIN, true, false, true));
        state.native.transition(MAIN, false, false, true);
        assert!(!state.native.transition(MAIN, true, false, true));
    }
    const MAIN: PhysicalKey = PhysicalKey::Code(KeyCode::Enter);
    const PAD: PhysicalKey = PhysicalKey::Code(KeyCode::NumpadEnter);

    #[test]
    fn ime_candidate_claim_uses_native_release_even_after_commit_or_focus_change() {
        for key in [MAIN, PAD] {
            let mut state = WindowEnterState::default();
            assert!(!state.native.transition(key, true, false, true));
            state.pending.insert(key, 1);
            assert!(!state.acknowledge(key));
            state.claim_pressed();
            assert!(state.pending.is_empty());
            // IME Commit or pane/modal focus changes do not reset physical
            // ownership. A repeated candidate Enter cannot execute anything.
            assert!(state.native.transition(key, true, false, true));
            assert!(!state.native.transition(key, false, true, true));
            assert!(state.native.transition(key, true, false, true));
            assert!(!state.native.transition(key, false, false, true));
            assert!(!state.native.transition(key, true, false, true));
        }
    }

    #[test]
    fn outside_origin_snapshot_stays_passive_until_recall() {
        for key in [MAIN, PAD] {
            let mut state = EnterState::default();
            assert!(!state.transition(key, true, true, true));
            assert!(state.pressed.contains(&key));
            assert!(state.owned.is_empty());
            state.claim_pressed();
            assert!(state.transition(key, true, false, true));
            assert!(!state.transition(key, false, false, true));
            assert!(!state.transition(key, true, false, true));
        }
    }

    #[test]
    fn synthetic_release_never_ends_ownership() {
        let mut state = EnterState::default();
        state.transition(MAIN, true, false, true);
        state.claim_pressed();
        assert!(!state.transition(MAIN, false, true, true));
        assert!(state.transition(MAIN, true, false, true));
        assert!(!state.transition(MAIN, false, false, true));
        assert!(!state.transition(MAIN, true, false, true));
    }

    #[test]
    fn synthetic_partner_joins_existing_owned_gesture_before_partial_release() {
        for (old, inherited) in [(MAIN, PAD), (PAD, MAIN)] {
            let mut state = EnterState::default();
            state.transition(old, true, false, true);
            state.claim_pressed();
            assert!(!state.transition(inherited, true, true, true));
            assert!(!state.transition(old, false, false, true));
            assert!(state.transition(inherited, true, false, true));
            assert!(!state.transition(inherited, false, false, true));
            assert!(!state.transition(inherited, true, false, true));
        }
    }

    #[test]
    fn overlapping_keys_release_independently_in_both_orders() {
        for (first, second) in [(MAIN, PAD), (PAD, MAIN)] {
            for release_first in [true, false] {
                let mut state = EnterState::default();
                state.transition(first, true, false, true);
                state.claim_pressed();
                assert!(state.transition(second, true, false, true));
                let (released, held) = if release_first {
                    (first, second)
                } else {
                    (second, first)
                };
                assert!(!state.transition(released, false, false, true));
                assert!(state.transition(held, true, false, true));
                assert!(!state.transition(held, false, false, true));
                assert!(!state.transition(first, true, false, true));
            }
        }
    }

    #[test]
    fn coalesced_partial_release_still_adopts_the_remaining_key() {
        let mut state = EnterState::default();
        state.transition(MAIN, true, false, true);
        state.transition(PAD, true, false, true);
        state.transition(MAIN, false, false, true);
        state.claim_pressed();
        assert!(state.transition(PAD, true, false, true));
        assert!(!state.transition(PAD, false, false, true));
    }

    #[test]
    fn unrelated_keys_and_layout_changed_release_pass() {
        let mut state = EnterState::default();
        state.transition(MAIN, true, false, true);
        state.claim_pressed();
        let letter = PhysicalKey::Code(KeyCode::KeyA);
        assert!(!state.transition(letter, true, false, false));
        assert!(!state.transition(letter, false, false, false));
        assert!(!state.transition(MAIN, false, false, false));
        assert!(state.owned.is_empty());
    }

    #[test]
    fn claims_are_window_scoped_and_blur_preserves_existing_owner() {
        let first = Id::unique();
        let second = Id::unique();
        let mut tracker = NativeEnterOwnership::default();
        tracker
            .windows
            .entry(first)
            .or_default()
            .native
            .transition(MAIN, true, true, true);
        tracker
            .windows
            .entry(second)
            .or_default()
            .native
            .transition(PAD, true, true, true);
        tracker.observe(first, &WindowEvent::Focused(true));
        tracker.claim_pressed();
        assert!(tracker.windows[&first].native.owned.contains(&MAIN));
        assert!(tracker.windows[&second].native.owned.is_empty());
        tracker.observe(first, &WindowEvent::Focused(false));
        assert!(tracker.windows[&first].native.owned.contains(&MAIN));
        tracker.observe(second, &WindowEvent::Focused(true));
        tracker.claim_pressed();
        assert!(tracker.windows[&second].native.owned.contains(&PAD));
        tracker.observe(first, &WindowEvent::Destroyed);
        assert!(!tracker.windows.contains_key(&first));
        assert_eq!(tracker.focused, Some(second));
    }
    #[test]
    fn queued_presses_remain_claimable_after_native_release() {
        let mut state = WindowEnterState::default();
        state.native.transition(MAIN, true, false, true);
        state.pending.insert(MAIN, 27);
        state.native.transition(MAIN, false, false, true);
        state.claim_pressed();
        for _ in 0..27 {
            assert!(state.acknowledge(MAIN));
        }
        assert!(state.pending.is_empty());
        assert!(state.pending_owned.is_empty());
        assert!(state.native.owned.is_empty());
        assert!(
            !state.native.transition(MAIN, true, false, true),
            "fresh physical press still passes after delivery drains"
        );
    }

    #[test]
    fn fresh_press_after_release_is_not_added_to_owned_delivery_prefix() {
        for key in [MAIN, PAD] {
            let mut state = WindowEnterState::default();
            state.native.transition(key, true, false, true);
            state.pending.insert(key, 2);
            state.claim_pressed();
            state.native.transition(key, false, false, true);
            assert!(!state.native.transition(key, true, false, true));
            *state.pending.get_mut(&key).unwrap() += 1;
            assert!(state.acknowledge(key));
            assert!(state.acknowledge(key));
            assert!(!state.acknowledge(key));
            assert!(state.pending.is_empty());
            assert!(state.pending_owned.is_empty());
        }
    }

    #[test]
    fn captured_query_text_does_not_claim_the_next_enter_in_the_batch() {
        let id = Id::unique();
        let mut tracker = NativeEnterOwnership {
            focused: Some(id),
            ..NativeEnterOwnership::default()
        };
        let state = tracker.windows.entry(id).or_default();
        state.native.transition(MAIN, true, false, true);
        state.pending.insert(MAIN, 1);
        let key = iced::keyboard::Key::Character("t".into());
        let event = iced::keyboard::Event::KeyPressed {
            key: key.clone(),
            modified_key: key,
            physical_key: iced_winit::conversion::physical_key(PhysicalKey::Code(KeyCode::KeyT)),
            location: iced::keyboard::Location::Standard,
            modifiers: iced::keyboard::Modifiers::empty(),
            text: Some("t".into()),
            repeat: false,
        };
        assert!(!tracker.acknowledge_captured(id, &event));
        let state = tracker.windows.get_mut(&id).unwrap();
        assert!(state.native.owned.is_empty());
        assert!(!state.acknowledge(MAIN));
    }

    #[test]
    fn captured_owned_delivery_does_not_reclaim_a_later_fresh_press() {
        for key in [MAIN, PAD] {
            let id = Id::unique();
            let mut tracker = NativeEnterOwnership {
                focused: Some(id),
                ..NativeEnterOwnership::default()
            };
            let state = tracker.windows.entry(id).or_default();
            state.native.transition(key, true, false, true);
            state.pending.insert(key, 1);
            state.claim_pressed();
            state.native.transition(key, false, false, true);
            state.native.transition(key, true, false, true);
            *state.pending.get_mut(&key).unwrap() += 1;
            let event = iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Enter),
                modified_key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Enter),
                physical_key: iced_winit::conversion::physical_key(key),
                location: if key == PAD {
                    iced::keyboard::Location::Numpad
                } else {
                    iced::keyboard::Location::Standard
                },
                modifiers: iced::keyboard::Modifiers::empty(),
                text: None,
                repeat: false,
            };
            assert!(tracker.acknowledge_captured(id, &event));
            assert!(!tracker.acknowledge(id, &event));
            assert!(tracker.windows[&id].native.owned.is_empty());
            assert!(tracker.windows[&id].pending.is_empty());
        }
    }

    #[test]
    fn visible_surface_does_not_claim_a_queued_fresh_confirmation() {
        let id = Id::unique();
        let mut tracker = NativeEnterOwnership {
            focused: Some(id),
            ..NativeEnterOwnership::default()
        };
        let state = tracker.windows.entry(id).or_default();
        state.pending.insert(MAIN, 1);
        // A query edit can refresh subscriptions before its coalesced Enter is
        // delivered. Surface visibility alone must leave that press usable.
        tracker.claim_held();
        assert!(!tracker.windows.get_mut(&id).unwrap().acknowledge(MAIN));
    }

    #[test]
    fn unclaimed_queued_terminal_input_is_unchanged() {
        let mut state = WindowEnterState::default();
        state.pending.insert(MAIN, 3);
        for _ in 0..3 {
            assert!(!state.acknowledge(MAIN));
        }
        assert!(state.pending.is_empty());
    }
    #[test]
    fn drawer_escape_guard_reads_native_composition_before_captured_widget_delivery() {
        let mut ownership = NativeEnterOwnership::default();
        let id = Id::unique();
        ownership.observe(id, &WindowEvent::Focused(true));
        ownership.observe(
            id,
            &WindowEvent::Ime(iced_winit::winit::event::Ime::Preedit(
                "中".into(),
                Some((0, 3)),
            )),
        );
        assert!(ownership.ime_composing());
        ownership.observe(
            id,
            &WindowEvent::Ime(iced_winit::winit::event::Ime::Commit("中".into())),
        );
        assert!(!ownership.ime_composing());
        ownership.observe(
            id,
            &WindowEvent::Ime(iced_winit::winit::event::Ime::Preedit(
                "文".into(),
                Some((0, 3)),
            )),
        );
        assert!(ownership.ime_composing());
        ownership.observe(id, &WindowEvent::Focused(false));
        assert!(!ownership.ime_composing());
    }

    const ESCAPE: PhysicalKey = PhysicalKey::Code(KeyCode::Escape);

    fn escape(state: &mut WindowEnterState, pressed: bool, synthetic: bool, repeat: bool) -> bool {
        state.filter_key(
            ESCAPE,
            &Key::Named(NamedKey::Escape),
            pressed,
            synthetic,
            repeat,
        )
    }

    #[test]
    fn codex_escape_cannot_dismiss_multiple_layers_across_focus_or_return_to_the_terminal() {
        let mut native = NativeEnterOwnership::default();
        let id = Id::unique();
        native.set_codex_open(Some(id), true);
        let state = native.windows.get_mut(&id).unwrap();
        assert!(!escape(state, true, false, false));
        assert!(escape(state, true, false, true));
        assert!(!escape(state, false, true, false));
        native.observe(id, &WindowEvent::Focused(false));
        native.observe(id, &WindowEvent::Focused(true));
        assert!(escape(
            native.windows.get_mut(&id).unwrap(),
            true,
            false,
            false
        ));
        native.set_codex_open(Some(id), false);
        let state = native.windows.get_mut(&id).unwrap();
        assert!(escape(state, true, false, true));
        assert!(!escape(state, false, false, false));
        assert!(!escape(state, true, false, false));
        assert!(!escape(state, true, false, true));
        native.set_codex_open(Some(id), true);
        let state = native.windows.get_mut(&id).unwrap();
        assert!(escape(state, true, false, true));
        assert!(!escape(state, false, false, false));
        assert!(!escape(state, true, false, false));
    }

    #[test]
    fn codex_ime_escape_preserves_the_focused_editor_and_admits_only_committed_text() {
        use iced::advanced::{
            input_method::Event as Input, layout, widget::operation::focusable, widget::Tree,
            Layout, Shell,
        };
        use iced::widget::{text_editor, Id as WidgetId};
        use iced::{keyboard, mouse, Event, Rectangle, Size};
        use iced_winit::winit::event::Ime;

        let renderer = iced::Renderer::Secondary(crate::test_renderer::software_renderer());
        for clear_first in [false, true] {
            let mut state = WindowEnterState {
                codex_open: true,
                ..Default::default()
            };
            let content = text_editor::Content::with_text("批注草稿");
            let id = WidgetId::unique();
            let mut view: iced::Element<'_, text_editor::Action> = text_editor(&content)
                .id(id.clone())
                .on_action(std::convert::identity)
                .into();
            let mut tree = Tree::new(view.as_widget());
            let bounds = Rectangle::with_size(Size::new(320., 92.));
            let node = view.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, bounds.size()),
            );
            let layout = Layout::new(&node);
            view.as_widget_mut()
                .operate(&mut tree, layout, &renderer, &mut focusable::focus(id));
            let mut fire = |event| {
                let mut messages = Vec::new();
                view.as_widget_mut().update(
                    &mut tree,
                    &event,
                    layout,
                    mouse::Cursor::Unavailable,
                    &renderer,
                    &mut iced::advanced::clipboard::Null,
                    &mut Shell::new(&mut messages),
                    &bounds,
                );
                messages
            };
            assert!(fire(Event::InputMethod(Input::Opened)).is_empty());
            state.ime.observe(&Ime::Preedit("ni".into(), None));
            assert!(fire(Event::InputMethod(Input::Preedit("ni".into(), None))).is_empty());
            if clear_first {
                state.ime.observe(&Ime::Preedit(String::new(), None));
                assert!(fire(Event::InputMethod(Input::Preedit(String::new(), None))).is_empty());
            }
            if !escape(&mut state, true, false, false) {
                let key = keyboard::Key::Named(keyboard::key::Named::Escape);
                fire(Event::Keyboard(keyboard::Event::KeyPressed {
                    key: key.clone(),
                    modified_key: key,
                    physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Escape),
                    modifiers: keyboard::Modifiers::empty(),
                    location: keyboard::Location::Standard,
                    text: None,
                    repeat: false,
                }));
            }
            assert_eq!(content.text(), "批注草稿");
            state.ime.observe(&Ime::Commit("你".into()));
            assert!(matches!(
                &fire(Event::InputMethod(Input::Commit("你".into())))[..],
                [text_editor::Action::Edit(text_editor::Edit::Paste(value))] if value.as_str() == "你"
            ));
            assert!(escape(&mut state, true, false, true));
            assert!(!escape(&mut state, false, false, false));
            assert!(!escape(&mut state, true, false, false));
        }
    }

    #[test]
    fn codex_candidate_deletion_cannot_remove_committed_text_on_repeat() {
        use iced_winit::winit::event::Ime;
        for (key, name) in [
            (KeyCode::Backspace, NamedKey::Backspace),
            (KeyCode::Delete, NamedKey::Delete),
        ] {
            let key = PhysicalKey::Code(key);
            let logical = Key::Named(name);
            let mut state = WindowEnterState {
                codex_open: true,
                ..Default::default()
            };
            assert!(!state.filter_key(key, &logical, true, false, false));
            assert!(!state.filter_key(key, &logical, false, false, false));
            state.ime.observe(&Ime::Preedit("候选".into(), None));
            assert!(state.filter_key(key, &logical, true, false, false));
            state.ime.observe(&Ime::Preedit(String::new(), None));
            assert!(state.filter_key(key, &logical, true, false, true));
            assert!(!state.filter_key(key, &logical, false, false, false));
            assert!(!state.filter_key(key, &logical, true, false, false));
            state.codex_open = false;
            state.ime.observe(&Ime::Preedit("候选".into(), None));
            assert!(!state.filter_key(key, &logical, true, false, false));
        }
    }

    #[test]
    fn codex_ime_ctrl_enter_cannot_reach_the_submit_binding_until_a_new_press() {
        use iced::keyboard::{key, Key as IcedKey, Modifiers};
        use iced::widget::text_editor::{KeyPress, Status};
        use iced_winit::winit::event::Ime;
        let submit = KeyPress {
            key: IcedKey::Named(key::Named::Enter),
            modified_key: IcedKey::Named(key::Named::Enter),
            physical_key: key::Physical::Code(key::Code::Enter),
            modifiers: Modifiers::CTRL,
            text: None,
            status: Status::Focused { is_hovered: false },
        };
        assert!(crate::ai_chats::composer_submit_key(&submit, false));
        for key in [MAIN, PAD] {
            let mut state = WindowEnterState {
                codex_open: true,
                ..Default::default()
            };
            state.ime.observe(&Ime::Preedit("候选".into(), None));
            let enter = Key::Named(NamedKey::Enter);
            assert!(state.filter_key(key, &enter, true, false, false));
            state
                .ime
                .observe(&Ime::CommitFromConsumedKey("候选".into()));
            assert!(state.filter_key(key, &enter, true, false, true));
            assert!(state.pending.is_empty());
            assert!(!state.filter_key(key, &enter, false, false, false));
            assert!(!state.filter_key(key, &enter, true, false, false));
            assert_eq!(state.pending.get(&key), Some(&1));
        }
    }
}
