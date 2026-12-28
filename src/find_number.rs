//! Keep the match number separate from the query and its selection.
//! Alt+G and the rest of its input batch share the same WindowKey route.
use super::{
    find_focus, resolve_keybinding_command, search::MatchNumber,
    search_workspace_navigation_command, widget_identity_scope, Frost, Message, SEARCH_INPUT_ID,
};
use iced::{
    keyboard::{
        key::{Named, Physical},
        Key, Modifiers,
    },
    widget::{button, container, operation, row, text, text_input, tooltip},
    Element, Length, Task,
};
use std::sync::Arc;

static NUMBER_INPUT_ID: once_cell::sync::Lazy<iced::widget::Id> =
    once_cell::sync::Lazy::new(|| iced::widget::Id::new("jterm-search-number"));

#[derive(Clone, Debug)]
pub(super) enum Action {
    Open(Arc<()>),
    Edit(Arc<()>, String),
    Confirm(Arc<()>),
    Cancel(Arc<()>),
    Paste(Arc<()>, Option<String>),
}

impl Frost {
    fn number_allowed(&self) -> bool {
        self.focused
            && self.search.is_open
            && self.terminal_mouse_active()
            && !self.native_enter_ownership.lock().ime_composing()
    }

    fn open_find_number(&mut self) -> Task<Message> {
        if self.active_projection_interaction_allowed() {
            if let Some(session) = self.sessions.get(self.active) {
                if self
                    .search
                    .open_number(&session.terminal, &mut self.search_dirty, session.id)
                {
                    return operation::focus(NUMBER_INPUT_ID.clone());
                }
            }
        }
        find_focus::refocus(SEARCH_INPUT_ID.clone())
    }

    fn confirm_find_number(&mut self) -> Task<Message> {
        if self.active_projection_interaction_allowed() {
            if let Some(session) = self.sessions.get(self.active) {
                if self
                    .search
                    .submit_number(&session.terminal, &mut self.search_dirty, session.id)
                {
                    self.reveal_current_search_match();
                }
            }
        }
        if self.search.number.is_some() {
            find_focus::refocus(NUMBER_INPUT_ID.clone())
        } else {
            find_focus::refocus(SEARCH_INPUT_ID.clone())
        }
    }

    pub(super) fn find_number_action(&mut self, action: Action) -> Task<Message> {
        let active = self.number_allowed();
        let editing = self.focused && self.search.is_open && self.terminal_mouse_active();
        if let Action::Open(token) = action {
            if active
                && self.search.number.is_none()
                && Arc::ptr_eq(&token, &self.search.copy_identity())
            {
                return self.open_find_number();
            }
            return Task::none();
        }
        let Some(number) = &mut self.search.number else {
            return Task::none();
        };
        match action {
            Action::Edit(token, value) if editing && Arc::ptr_eq(&token, &number.token) => {
                number.edit(&value);
            }
            Action::Cancel(token) if active && Arc::ptr_eq(&token, &number.token) => {
                self.search.number = None;
                return find_focus::refocus(SEARCH_INPUT_ID.clone());
            }
            Action::Confirm(token) if active && Arc::ptr_eq(&token, &number.token) => {
                return self.confirm_find_number();
            }
            Action::Paste(token, value) => {
                let accepted = number.finish_paste(&token, value.as_deref().filter(|_| active));
                if active && accepted {
                    return operation::move_cursor_to_end(NUMBER_INPUT_ID.clone());
                }
            }
            _ => {}
        }
        Task::none()
    }

    pub(super) fn find_number_key(
        &mut self,
        key: &Key,
        physical: Physical,
        modifiers: Modifiers,
        repeat: bool,
        text: Option<&str>,
    ) -> Option<Task<Message>> {
        let open = find_focus::find_number_chord(key, modifiers);
        if !self.search.is_open || (!open && self.search.number.is_none()) {
            return None;
        }
        if repeat || !self.number_allowed() {
            return Some(Task::none());
        }
        if let Some(command) =
            search_workspace_navigation_command(&self.keybindings, key, modifiers)
        {
            self.clipboard_key_hold.claim(physical);
            self.search.number = None;
            return Some(self.dispatch_command(command).unwrap_or_else(Task::none));
        }
        if open {
            self.clipboard_key_hold.claim(physical);
            if self.search.number.is_none()
                && resolve_keybinding_command(&self.keybindings, key, modifiers).is_none()
            {
                return Some(self.open_find_number());
            }
            return Some(Task::none());
        }
        let number = self.search.number.as_mut()?;
        // A newly opened field may not exist when the next paste or digit
        // arrives. Captured input is already handled by its text editor.
        let task = match key {
            Key::Named(Named::Escape) => {
                self.clipboard_key_hold.claim(physical);
                self.search.number = None;
                find_focus::refocus(SEARCH_INPUT_ID.clone())
            }
            Key::Named(Named::Enter) if modifiers.is_empty() => {
                // Consume repeats of this physical key after the query
                // regains focus, while accepting a fresh Enter immediately.
                self.clipboard_key_hold.claim(physical);
                self.confirm_find_number()
            }
            Key::Named(Named::Backspace) if modifiers.is_empty() => {
                number.pop();
                operation::move_cursor_to_end(NUMBER_INPUT_ID.clone())
            }
            Key::Character(c)
                if c.eq_ignore_ascii_case("f")
                    && modifiers == (Modifiers::CTRL | Modifiers::SHIFT) =>
            {
                self.clipboard_key_hold.claim(physical);
                self.search.close();
                Task::none()
            }
            _ if find_focus::is_editor_paste(key, modifiers) => {
                self.clipboard_key_hold.claim(physical);
                let token = number.begin_paste();
                iced::clipboard::read()
                    .map(move |value| Message::SearchNumber(Action::Paste(token.clone(), value)))
            }
            _ if !modifiers.control() && !modifiers.alt() && !modifiers.logo() => {
                if let Some(value) = text {
                    number.push(value);
                }
                operation::move_cursor_to_end(NUMBER_INPUT_ID.clone())
            }
            _ => Task::none(),
        };
        Some(task)
    }

    pub(super) fn find_number_button(
        &self,
        position: tooltip::Position,
    ) -> Element<'static, Message> {
        let token = self.search.copy_identity();
        let size = self.effective_font_size();
        let can_open = self.sessions.get(self.active).is_some_and(|session| {
            self.search.can_present(session.id, self.search_dirty)
                && self.search.matches.len() >= 2
                && self.active_projection_interaction_allowed()
        });
        let hint = if resolve_keybinding_command(
            &self.keybindings,
            &Key::Character("g".into()),
            Modifiers::ALT,
        )
        .is_none()
        {
            "Go to match by number (Alt+G)"
        } else {
            "Go to match by number"
        };
        let trigger = button(text("Go to…").size(size))
            .on_press_maybe(can_open.then(|| Message::SearchNumber(Action::Open(token.clone()))))
            .padding([3, 7])
            .style(button::secondary);
        widget_identity_scope::scope(
            token,
            tooltip(trigger, text(hint).size(size), position).style(self.popup_style()),
        )
    }

    pub(super) fn find_number_controls<'a>(
        &'a self,
        number: &'a MatchNumber,
    ) -> Element<'a, Message> {
        let size = self.effective_font_size();
        let count = self.search.matches.len();
        let ready = number.parsed(count).is_some();
        let token = number.token.clone();
        let editor = find_focus::input_with_keys(
            NUMBER_INPUT_ID.clone(),
            &number.value,
            text_input("1", &number.value)
                .style(self.popup_input_style())
                .size(size)
                .width(Length::Fixed((size * 5.5).max(76.0)))
                .on_input(move |value| Message::SearchNumber(Action::Edit(token.clone(), value))),
            None,
            self.terminal_mouse_active(),
            Some(find_focus::PickerKeys::TerminalNumber(
                self.clipboard_key_hold.held(),
            )),
        );
        let submit = button(text("Go").size(size))
            .on_press_maybe(
                ready.then(|| Message::SearchNumber(Action::Confirm(number.token.clone()))),
            )
            .padding([3, 8]);
        let cancel = button(text("Cancel").size(size))
            .padding([3, 8])
            .style(button::secondary)
            .on_press(Message::SearchNumber(Action::Cancel(number.token.clone())));
        let range = if number.value.is_empty() || ready {
            text(format!("of {count}")).size(size)
        } else {
            text(format!("Enter 1–{count}"))
                .size(size)
                .color(self.c_accent())
        };
        let controls = row![
            text("Match").size(size),
            editor,
            range,
            widget_identity_scope::scope_key((count, number.value.clone()), submit),
            cancel,
        ]
        .spacing(6)
        .align_y(iced::Alignment::Center)
        .wrap();
        widget_identity_scope::scope(number.token.clone(), container(controls))
    }
}
