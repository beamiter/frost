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
        let step = find_focus::find_move(key, modifiers);
        let copy = find_focus::find_copy_chord(key, modifiers);
        if step.is_none() && !paste && copy.is_none() {
            return None;
        }
        if repeat || !self.focused || !self.terminal_mouse_active() {
            return Some(Task::none());
        }
        if self.native_enter_ownership.lock().ime_composing() {
            return Some(Task::none());
        }
        self.clipboard_key_hold.claim(physical);
        if let Some(command) =
            search_workspace_navigation_command(&self.keybindings, key, modifiers)
        {
            return Some(self.dispatch_command(command).unwrap_or_else(Task::none));
        }
        if let Some(movement) = step {
            self.navigate_search(movement);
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
        let part = copy?;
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
                    FindCopy::Matches if self.search.matches.len() > 1 => {
                        format!("Copied {} matches", self.search.matches.len())
                    }
                    FindCopy::Match | FindCopy::Matches => "Copied match".to_owned(),
                    FindCopy::Rows if self.search.matching_rows > 1 => {
                        format!("Copied {} matching rows", self.search.matching_rows)
                    }
                    FindCopy::Line | FindCopy::Rows => "Copied terminal row".to_owned(),
                };
                self.push_toast(
                    note,
                    ToastKind::FindCopy {
                        identity: request.identity,
                        warning: false,
                    },
                );
                Task::batch([iced::clipboard::write(value), refocus])
            }
            Err(reason) => {
                self.push_toast(
                    reason,
                    ToastKind::FindCopy {
                        identity: request.identity,
                        warning: true,
                    },
                );
                refocus
            }
        }
    }

    /// Use the normal expiry timer, but hide a notice as soon as the
    /// selection, query, pane or active screen changes.
    pub(super) fn find_copy_feedback(&self) -> Option<(&str, bool)> {
        let current = self.search.copy_identity();
        self.toasts
            .iter()
            .rev()
            .find_map(|toast| match &toast.kind {
                ToastKind::FindCopy { identity, warning } if Arc::ptr_eq(identity, &current) => {
                    Some((toast.text.as_str(), *warning))
                }
                _ => None,
            })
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
                       label: iced::widget::Text<'static>,
                       hint: &'static str,
                       shortcut: &'static str,
                       mods: Modifiers| {
            let blocked = if part.batch() {
                self.search.batch_copy_error()
            } else {
                None
            };
            let action = session.filter(|_| blocked.is_none()).map(|s| {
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
            let help = if let Some(reason) = blocked {
                reason.to_owned()
            } else if available {
                format!("{hint} ({shortcut})")
            } else {
                hint.to_owned()
            };
            tooltip(
                button(label.size((size - 1.0).max(10.0)))
                    .padding([3, if compact { 3 } else { 7 }])
                    .style(self.ghost_btn_style())
                    .on_press_maybe(action),
                iced::widget::container(text(help)).max_width(310.0),
                tooltip::Position::Bottom,
            )
            .style(self.popup_style())
        };
        let mut buttons = row![
            control(
                FindCopy::Match,
                text(if compact { "Copy hit" } else { "Copy match" }),
                "Copy highlighted text",
                "Ctrl+Y",
                Modifiers::CTRL
            ),
            control(
                FindCopy::Line,
                text("Copy row"),
                "Copy this terminal row without a newline",
                "Ctrl+Shift+Y",
                Modifiers::CTRL | Modifiers::SHIFT
            ),
        ]
        .spacing(2);
        if self.search.matching_rows > 1 {
            let label = if compact {
                "All rows".to_owned()
            } else if self.search_dirty {
                "Copy rows".to_owned()
            } else {
                format!("Copy {} rows", self.search.matching_rows)
            };
            buttons = buttons.push(control(
                FindCopy::Rows,
                text(label),
                "Copy all matching rows once, including folded rows and scrollback",
                "Ctrl+Alt+Y",
                Modifiers::CTRL | Modifiers::ALT,
            ));
        }
        if self.search.matches.len() > 1 {
            let label = if compact {
                "All hits".to_owned()
            } else if self.search_dirty {
                "Copy hits".to_owned()
            } else {
                format!("Copy {} hits", self.search.matches.len())
            };
            buttons = buttons.push(control(
                FindCopy::Matches,
                text(label),
                "Copy every match on its own line, including repeats",
                "Ctrl+Alt+Shift+Y",
                Modifiers::CTRL | Modifiers::ALT | Modifiers::SHIFT,
            ));
        }
        widget_identity_scope::scope(identity, buttons.wrap())
    }
}
