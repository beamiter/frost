//! Terminal Find clipboard actions without moving the viewport, changing
//! the terminal selection, or sending text to the prompt.
use super::{
    find_focus, search::FindCopy, search_workspace_navigation_command, widget_identity_scope,
    Frost, Message, ToastKind, SEARCH_INPUT_ID,
};
use iced::{
    keyboard::{key::Physical, Key, Modifiers},
    widget::{button, row, text, tooltip},
    Element, Task,
};
use std::sync::Arc;

/// Retain the result identity, never its potentially sensitive contents.
#[derive(Clone, Debug)]
pub(super) struct Request {
    pub session_id: usize,
    pub identity: Arc<()>,
    pub part: FindCopy,
}

impl Frost {
    pub(super) fn toggle_find(&mut self) -> Task<Message> {
        self.search.toggle();
        self.recompute_search();
        if !self.search.is_open {
            return Task::none();
        }
        // Reopening selects the previous query. Pasting replaces it whether
        // the key lands before or after the new editor takes focus.
        let focus = iced::widget::operation::focus(SEARCH_INPUT_ID.clone());
        if self.search.query.is_empty() {
            focus
        } else {
            focus.chain(iced::widget::operation::select_all(SEARCH_INPUT_ID.clone()))
        }
    }

    pub(super) fn find_command_key(
        &mut self,
        key: &Key,
        physical: Physical,
        modifiers: Modifiers,
        repeat: bool,
    ) -> Option<Task<Message>> {
        if !self.search.is_open {
            return None;
        }
        let paste = modifiers == Modifiers::CTRL && find_focus::is_editor_paste(key, modifiers);
        // While a button is pressed the field can temporarily lose focus.
        // Preserve F3 navigation so moving away also retires the old button.
        let step = find_focus::is_find_step(key, modifiers);
        if !step && !paste && !find_focus::is_picker_copy_chord(key, modifiers) {
            return None;
        }
        if repeat || !self.focused || !self.terminal_mouse_active() {
            return Some(Task::none());
        }
        if self.native_enter_ownership.lock().ime_composing() {
            return Some(Task::none());
        }
        if !step {
            self.clipboard_key_hold.claim(physical);
        }
        if let Some(command) =
            search_workspace_navigation_command(&self.keybindings, key, modifiers)
        {
            return Some(self.dispatch_command(command).unwrap_or_else(Task::none));
        }
        if step {
            self.navigate_search(modifiers.shift());
            return Some(find_focus::refocus(SEARCH_INPUT_ID.clone()));
        }
        let session_id = self.sessions.get(self.active)?.id;
        // Captured pastes belong to the editor. Ctrl+V can also arrive in
        // the opening batch, before that editor exists.
        if paste {
            let token = self.search.begin_opening_paste();
            return Some(
                iced::clipboard::read()
                    .map(move |text| Message::SearchOpeningPaste(session_id, token.clone(), text)),
            );
        }
        // Use the selection *after* earlier Enter/arrow keys in this batch.
        let part = if modifiers.shift() {
            FindCopy::Line
        } else {
            FindCopy::Match
        };
        let request = Request {
            session_id,
            identity: self.search.copy_identity(),
            part,
        };
        Some(self.copy_find_result(request))
    }

    pub(super) fn finish_find_paste(
        &mut self,
        session_id: usize,
        token: &Arc<()>,
        text: Option<String>,
    ) -> Task<Message> {
        let active = self.focused
            && self.search.is_open
            && self.terminal_mouse_active()
            && self
                .sessions
                .get(self.active)
                .is_some_and(|s| s.id == session_id)
            && !self.native_enter_ownership.lock().ime_composing();
        if !self
            .search
            .finish_opening_paste(token, text.filter(|_| active))
        {
            return Task::none();
        }
        self.recompute_search();
        if active && !self.search.query_rejected() {
            iced::widget::operation::move_cursor_to_end(SEARCH_INPUT_ID.clone())
        } else {
            Task::none()
        }
    }

    pub(super) fn copy_find_result(&mut self, request: Request) -> Task<Message> {
        if !self.focused
            || !self.terminal_mouse_active()
            || !self.active_projection_interaction_allowed()
            || !self.search.is_open
            || self.native_enter_ownership.lock().ime_composing()
            || !Arc::ptr_eq(&self.search.copy_identity(), &request.identity)
        {
            return Task::none();
        }
        let Some(session) = self
            .sessions
            .get(self.active)
            .filter(|s| s.id == request.session_id)
        else {
            return Task::none();
        };
        let copy = self.search.copy_text(
            &session.terminal,
            session.id,
            self.search_dirty,
            request.part,
        );
        let refocus = find_focus::refocus(SEARCH_INPUT_ID.clone());
        match copy {
            Ok(value) => {
                let note = match request.part {
                    FindCopy::Match => "Copied match",
                    FindCopy::Line => "Copied terminal row",
                };
                self.push_toast(note, ToastKind::Success);
                Task::batch([iced::clipboard::write(value), refocus])
            }
            Err(reason) => {
                self.push_toast(reason, ToastKind::Warning);
                refocus
            }
        }
    }

    pub(super) fn find_copy_buttons(&self) -> Element<'static, Message> {
        let session = self.sessions.get(self.active).filter(|s| {
            self.terminal_mouse_active()
                && self.active_projection_interaction_allowed()
                && self.search.can_copy(&s.terminal, s.id, self.search_dirty)
        });
        let identity = self.search.copy_identity();
        let size = self.effective_font_size();
        let compact = self.win_size.width < 52.0 * size;
        let control = |part: FindCopy,
                       label: &'static str,
                       hint: &'static str,
                       shortcut: &'static str,
                       mods: Modifiers| {
            let action = session.map(|s| {
                Message::SearchCopy(Request {
                    session_id: s.id,
                    identity: identity.clone(),
                    part,
                })
            });
            let available = search_workspace_navigation_command(
                &self.keybindings,
                &Key::Character("y".into()),
                mods,
            )
            .is_none();
            let help = if available {
                format!("{hint} ({shortcut})")
            } else {
                hint.to_owned()
            };
            tooltip(
                button(text(label).size((size - 1.0).max(10.0)))
                    .padding([3, 7])
                    .style(self.ghost_btn_style())
                    .on_press_maybe(action),
                text(help),
                tooltip::Position::Bottom,
            )
            .style(self.popup_style())
        };
        let buttons = row![
            control(
                FindCopy::Match,
                if compact { "Copy hit" } else { "Copy match" },
                "Copy highlighted text",
                "Ctrl+Y",
                Modifiers::CTRL
            ),
            control(
                FindCopy::Line,
                "Copy row",
                "Copy this terminal row without a newline",
                "Ctrl+Shift+Y",
                Modifiers::CTRL | Modifiers::SHIFT
            ),
        ]
        .spacing(2);
        widget_identity_scope::scope(identity, buttons)
    }
}
