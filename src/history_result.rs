//! Copy a history result or its filtered page without recalling anything into a prompt.

use crate::{
    find_focus,
    history_picker::{CommandPreview, CopyFeedback, CopyPart, CopyRequest, HistoryPickerState},
    widget_identity_scope, Frost, Message, HISTORY_PICKER_INPUT_ID,
};
use iced::{
    keyboard::{Key, Modifiers},
    widget::{button, rich_text, row, text, tooltip},
    Element, Font, Length, Task,
};

impl Frost {
    pub(super) fn history_command_line(
        &self,
        preview: CommandPreview,
    ) -> Element<'static, Message> {
        let CommandPreview { text, matched } = preview;
        if let Some(range) = matched {
            if let Some(hit) = text.get(range.clone()).filter(|s| !s.is_empty()) {
                return rich_text([
                    text::Span::new(text[..range.start].to_owned()),
                    crate::theme::search_match_span(hit.to_owned(), self.c_panel()),
                    text::Span::new(text[range.end..].to_owned()),
                ])
                .font(Font::MONOSPACE)
                .size(self.effective_font_size())
                .wrapping(text::Wrapping::WordOrGlyph)
                .width(Length::Fill)
                .into();
            }
        }
        self.popup_text(text)
            .font(Font::MONOSPACE)
            .wrapping(text::Wrapping::WordOrGlyph)
            .width(Length::Fill)
            .into()
    }

    pub(super) fn history_copy_key(
        &mut self,
        key: &Key,
        mods: Modifiers,
        repeat: bool,
    ) -> Option<Task<Message>> {
        let directory_key = mods == Modifiers::ALT
            && matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("d"));
        if directory_key && self.keybindings.get_command("alt+d").is_some() {
            return None;
        }
        if !directory_key && !find_focus::is_copy_key(key) {
            return None;
        }
        let state = self.history_picker.as_mut()?;
        if state.copy_key_claimed && repeat {
            return Some(Task::none());
        }
        if !directory_key && !find_focus::is_picker_copy_chord(key, mods) {
            return None;
        }
        if repeat {
            return Some(Task::none());
        }
        state.copy_key_claimed = true;
        let part = if directory_key {
            CopyPart::Directory
        } else if mods.alt() {
            CopyPart::PageJson
        } else if mods.shift() {
            CopyPart::Directory
        } else {
            CopyPart::Command
        };
        Some(match state.copy_request(part) {
            Some(request) => self.copy_history_result(&request),
            None => Task::none(),
        })
    }

    pub(super) fn copy_history_result(&mut self, request: &CopyRequest) -> Task<Message> {
        if !self.focused {
            return Task::none();
        }
        let source = self
            .history_picker
            .as_ref()
            .and_then(HistoryPickerState::target_session_id);
        let available = self.sessions.get(self.active).is_some_and(|session| {
            Some(session.id) == source && session.view_attachment.attached()
        }) && !self.reference_private_title();
        if !available || self.native_enter_ownership.lock().ime_composing() {
            return Task::none();
        }
        let Some(state) = self.history_picker.as_mut() else {
            return Task::none();
        };
        let previous = state.copy_feedback();
        let Some(value) = state.copy_selected(request) else {
            // A missing directory or oversized page is reported inline.
            // Expired clicks must not even move focus or scroll the new list.
            return if state.copy_feedback() != previous {
                self.history_picker_snap_task()
            } else {
                Task::none()
            };
        };
        Task::batch([
            iced::clipboard::write(value.into_owned()),
            find_focus::refocus(HISTORY_PICKER_INPUT_ID.clone()),
            self.history_picker_snap_task(),
        ])
    }

    pub(super) fn history_copy_feedback(
        &self,
        state: &HistoryPickerState,
    ) -> Option<Element<'_, Message>> {
        let feedback = state.copy_feedback()?;
        let label = match feedback {
            CopyFeedback::Command => "Copied command",
            CopyFeedback::Directory => "Copied directory",
            CopyFeedback::NoDirectory => "No recorded directory",
            CopyFeedback::PageJson => "Copied page JSON",
            CopyFeedback::PageTooLarge => "Page exceeds 1 MiB",
        };
        Some(
            self.popup_text(label)
                .style(
                    if matches!(
                        feedback,
                        CopyFeedback::NoDirectory | CopyFeedback::PageTooLarge
                    ) {
                        text::warning
                    } else {
                        text::success
                    },
                )
                .into(),
        )
    }

    pub(super) fn history_copy_controls(
        &self,
        state: &HistoryPickerState,
        scroll_panel: bool,
    ) -> Element<'_, Message> {
        let action = |label: &'static str, help: &'static str, part, enabled: bool| {
            tooltip(
                button(self.popup_text(label))
                    .padding([3, 7])
                    .style(self.picker_control_style(false))
                    .on_press_maybe(
                        state
                            .copy_request(part)
                            .filter(|_| enabled)
                            .map(Message::HistoryPickerCopy),
                    ),
                help,
                tooltip::Position::Top,
            )
            .style(self.popup_style())
        };
        // Leave room for both panel margins and the shared scrollbar.
        let compact = self.win_size.width < 64.0 + self.effective_font_size() * 26.0;
        let has_directory = state.selected_has_directory();
        let mut controls = row![
            action(
                if compact { "Copy cmd" } else { "Copy command" },
                "Copy the full selected command (Ctrl+Y)",
                CopyPart::Command,
                true
            ),
            action(
                if compact {
                    "Copy dir"
                } else {
                    "Copy directory"
                },
                if has_directory {
                    "Copy the recorded working directory (Alt+D or Ctrl+Shift+Y)"
                } else {
                    "No working directory was recorded for this command"
                },
                CopyPart::Directory,
                has_directory
            ),
            action(
                if compact {
                    "Page JSON"
                } else {
                    "Copy page JSON"
                },
                "Copy this page with full commands and run details (Ctrl+Alt+Y)",
                CopyPart::PageJson,
                true
            ),
        ]
        .spacing(6)
        .align_y(iced::Alignment::Center);
        if !scroll_panel {
            controls = controls.extend(self.history_copy_feedback(state));
        }
        // Press and release must refer to the same selection, even when
        // the new command occupies exactly the same pixels after filtering.
        widget_identity_scope::scope(state.copy_identity(), controls.wrap())
    }
}
