//! Keep the temporary path view and editor bound to the initiating PTY.
use super::codex_preview::{self, Action, Feedback, Poll, Preview, Target};
use super::{
    projected_live_grid_cell, vim9_ide, Frost, Message, MouseButton, MouseInput, Session, Task,
    TerminalAttachment, ToastKind,
};
use iced::keyboard::Key;
use jterm_core::vim9::Vim9EntryRequest;

#[derive(Default)]
pub(super) struct Input {
    pending: Option<(TerminalAttachment, i32, Preview)>,
    press: Option<(usize, Action)>,
    sandbox_press: Option<(usize, usize, usize, String)>,
}

pub(super) fn key_action(
    key: &Key,
    text: Option<&str>,
    no_modifier: bool,
    repeat: bool,
) -> Option<Action> {
    let Key::Character(value) = key else {
        return None;
    };
    if !no_modifier || repeat || value.len() != 1 || text.is_some_and(|s| s != value.as_str()) {
        return None;
    }
    Action::key(value.chars().next()?)
}

fn sandbox_prefix(chars: impl Iterator<Item = char>) -> bool {
    let prefix = b"sandbox:/mnt/data/";
    let mut matched = 0;
    for ch in chars {
        if ch == char::from(prefix[matched]) {
            matched += 1;
            if matched == prefix.len() {
                return true;
            }
        } else {
            matched = usize::from(ch == 's');
        }
    }
    false
}

pub(super) fn sandbox_row_candidate(view: &super::terminal::ProjectedViewport, row: usize) -> bool {
    view.row_view().get(row).is_some_and(|cells| {
        sandbox_prefix(cells.iter().map(|cell| {
            if cell.flags.concealed() {
                ' '
            } else {
                cell.character
            }
        }))
    })
}

pub(super) fn sandbox_uri(
    view: &super::terminal::ProjectedViewport,
    row: usize,
    col: usize,
) -> Option<String> {
    let cells = view.row_view().get(row)?;
    let mut text = String::new();
    let mut index = None;
    for (x, cell) in cells.iter().enumerate() {
        if cell.flags.wide_continuation() {
            continue;
        }
        if x == col || (x + 1 == col && cells.get(col).is_some_and(|c| c.flags.wide_continuation()))
        {
            index = Some(text.chars().count());
        }
        if cell.flags.concealed() {
            text.push(' ');
        } else if let Some(cluster) = view.native_cluster_text(row, x) {
            text.push_str(cluster);
        } else {
            text.push(cell.character);
        }
    }
    codex_preview::sandbox::link_at(&text, index?).map(str::to_owned)
}

impl Session {
    // Refuse to queue a synthetic key that could outlive this foreground job.
    fn toggle_preview_path(&self, group: i32) -> bool {
        self.chat_backlog().is_some_and(|queue| queue.is_empty())
            && self.pty_is_alive()
            && self
                .pty
                .try_write_control_byte(b'p', |current| current == group)
    }

    fn preview_screen(&self) -> Option<String> {
        let term = &self.terminal;
        if self.managed_remote
            || self.transcript_read_only()
            || !self.paste_order.is_empty()
            || !term.is_alt_buffer_active()
            || term.codex_state.is_none()
            || term.vt.sync_output.active
            || term.is_cursor_visible()
            || term.scroll_offset != 0
            || !term.preedit_text.is_empty()
        {
            return None;
        }
        let grid = &term.vt.screen.grid;
        let mut screen = String::new();
        for row in 0..grid.rows() {
            for (col, cell) in grid[row].iter().enumerate() {
                if cell.flags.concealed() {
                    return None;
                }
                if !cell.flags.wide_continuation() {
                    if let Some(cluster) = self.projection.native_cluster_text(row, col) {
                        screen.push_str(cluster);
                    } else {
                        screen.push(cell.character);
                    }
                }
            }
            screen.push('\n');
        }
        Some(screen)
    }
}

impl Frost {
    fn preview_request(&self, action: Action) -> Option<Preview> {
        if !self.focused
            || !self.terminal_input_active()
            || !self.active_projection_interaction_allowed()
        {
            return None;
        }
        let session = self.sessions.get(self.active)?;
        let grid = &session.terminal.vt.screen.grid;
        // Reject Command Center keystrokes before flattening the grid.
        // The path-view poll still examines the complete screen.
        if !grid.row_slice(0)?.iter().any(|cell| cell.character == '×') {
            return None;
        }
        let mut preview = Preview::begin(&session.preview_screen()?, session.child_pid, action)?;
        preview
            .capture(|row, col| {
                let cell = grid.row_slice(row)?.get(col)?;
                Some((
                    cell.flags.dim(),
                    cell.background != crate::terminal::Color::Default,
                    cell.flags.inverse(),
                ))
            })
            .then_some(preview)
    }

    pub(super) fn begin_preview_open(&mut self, action: Action) -> Option<Task<Message>> {
        let preview = self.preview_request(action)?;
        let session = &mut self.sessions[self.active];
        let ticket = session.view_attachment.input_ticket()?;
        let group = jterm_core::process::tty_foreground_pgid(session.master_fd)?;
        if let Some(feedback) = session.codex_collection.local(&preview) {
            let kind = ToastKind::CodexPreview(session.id);
            self.cancel_preview_request();
            return Some(match feedback {
                Feedback::Notice(message) => {
                    self.push_toast_for(
                        message.replace('\n', "  |  "),
                        kind,
                        std::time::Duration::from_secs(8),
                    );
                    Task::none()
                }
                Feedback::Copy { text, message } => {
                    self.push_toast(message, kind);
                    iced::clipboard::write(text)
                }
            });
        }
        if session.toggle_preview_path(group) {
            self.preview_input.pending = Some((ticket, group, preview));
        } else {
            self.push_toast(
                "Codex is busy. Try opening the file again.",
                ToastKind::Warning,
            );
        }
        Some(Task::none())
    }

    pub(super) fn sandbox_mouse(&mut self, id: usize, input: MouseInput) {
        let candidate = |this: &Self, row, col| -> Option<String> {
            if !this.focused
                || !this.terminal_input_active()
                || !this.active_projection_interaction_allowed()
            {
                return None;
            }
            let session = this.sessions.get(this.active)?;
            if session.id != id
                || session.managed_remote
                || session.transcript_read_only()
                || !session.view_attachment.attached()
                || !session.terminal.preedit_text.is_empty()
                || session.presentation_held()
                || !session.terminal.is_alt_buffer_active()
                || codex_preview::foreground_codex(session.child_pid).is_none()
                || projected_live_grid_cell(&session.terminal, &session.projection, row, col)
                    != Some((col, row))
            {
                return None;
            }
            sandbox_uri(&session.projection, row, col)
        };
        match input {
            MouseInput::Press {
                button: MouseButton::Left,
                ctrl: false,
                alt: false,
                shift: false,
                count: 1,
                row,
                col,
                link: false,
                ..
            } => {
                self.preview_input.sandbox_press =
                    candidate(self, row, col).map(|uri| (id, row, col, uri));
            }
            MouseInput::Release {
                button: MouseButton::Left,
                row,
                col,
            } => {
                if let Some((owner, r, c, uri)) = self.preview_input.sandbox_press.take() {
                    if (owner, r, c) == (id, row, col)
                        && candidate(self, row, col).as_deref() == Some(uri.as_str())
                    {
                        if let Err(error) = codex_preview::sandbox::open(&uri) {
                            self.push_toast(error.to_string(), ToastKind::Warning);
                        }
                    }
                }
            }
            MouseInput::Drag { .. } | MouseInput::Press { .. } | MouseInput::Wheel { .. } => {
                self.preview_input.sandbox_press = None
            }
            _ => {}
        }
    }

    pub(super) fn preview_mouse(&mut self, id: usize, input: MouseInput) -> Option<Task<Message>> {
        if matches!(input, MouseInput::Press { .. } | MouseInput::Wheel { .. }) {
            self.cancel_preview_request();
        }
        match input {
            MouseInput::Press {
                button: MouseButton::Left,
                ctrl: false,
                alt: false,
                shift: false,
                app_eligible: true,
                link: false,
                count,
                col,
                row,
                ..
            } => {
                self.preview_input.press = None;
                let session = &self.sessions[self.active];
                let action = Action::Click {
                    row,
                    col,
                    double: count == 2,
                };
                if session.id == id
                    && (count == 2
                        || (count == 1
                            && row > 0
                            && row.saturating_add(8) >= session.terminal.vt.screen.grid.rows()))
                    && projected_live_grid_cell(&session.terminal, &session.projection, row, col)
                        == Some((col, row))
                    && self.preview_request(action).is_some()
                {
                    self.preview_input.press = Some((id, action));
                    return Some(Task::none());
                }
            }
            MouseInput::Release {
                button: MouseButton::Left,
                row,
                col,
            } => {
                if self.preview_input.press.is_some_and(|press| press.0 == id) {
                    if let Some((
                        _,
                        Action::Click {
                            row: start,
                            col: column,
                            double,
                        },
                    )) = self.preview_input.press.take()
                    {
                        if (row, col) == (start, column) && self.sessions[self.active].id == id {
                            let task = self.begin_preview_open(Action::Click { row, col, double });
                            return Some(task.unwrap_or_else(Task::none));
                        }
                    }
                    return Some(Task::none());
                }
            }
            MouseInput::Drag { .. } | MouseInput::Press { .. } => self.preview_input.press = None,
            _ => {}
        }
        None
    }

    pub(super) fn cancel_preview_request(&mut self) {
        self.preview_input.sandbox_press = None;
        self.preview_input.pending = None;
    }

    pub(super) fn clear_stale_preview(&mut self) {
        if (self.preview_input.pending.is_some() || self.preview_input.press.is_some())
            && (!self.focused
                || !self.terminal_input_active()
                || self.sessions.get(self.active).is_none_or(|session| {
                    self.preview_input
                        .pending
                        .as_ref()
                        .is_some_and(|(ticket, _, _)| !session.view_attachment.matches(ticket))
                        || self
                            .preview_input
                            .press
                            .is_some_and(|press| press.0 != session.id)
                }))
        {
            self.preview_input = Input::default();
        }
    }

    // Only check newly parsed output of the originating pane. No idle polling or
    // clipboard reads. Wait out split synchronized frames.
    pub(super) fn preview_output(&mut self) -> Option<Task<Message>> {
        let (ticket, group, request) = self.preview_input.pending.as_ref()?;
        let group = *group;
        let session = self.sessions.get(self.active)?;
        if session.terminal.vt.sync_output.active {
            return None;
        }
        let result = if self.focused
            && self.terminal_input_active()
            && session.view_attachment.matches(ticket)
        {
            session
                .preview_screen()
                .map(|screen| request.poll(&screen, session.child_pid))
        } else {
            None
        };
        if result == Some(Poll::Waiting) {
            return None;
        }
        self.preview_input.pending = None;
        let Poll::Restore(target) = result? else {
            return None;
        };
        let session = &mut self.sessions[self.active];
        let id = session.id;
        if !session.toggle_preview_path(group) {
            return None;
        }
        match target {
            Some(Target::System(path)) => {
                if let Err(error) = codex_preview::open_system(&path) {
                    self.push_toast(format!("Cannot open file: {error}"), ToastKind::Warning);
                }
            }
            Some(Target::Notice(message)) => self.push_toast(message, ToastKind::Warning),
            Some(Target::Collect(excerpt)) => {
                let message = session.codex_collection.add(excerpt);
                self.push_toast(message, ToastKind::CodexPreview(id));
            }
            Some(Target::Copy { text, message }) => {
                self.push_toast(message, ToastKind::CodexPreview(id));
                return Some(iced::clipboard::write(text));
            }
            Some(Target::Vim(path, start)) => {
                let (editor, task) = vim9_ide::Ide::embedded(
                    Vim9EntryRequest::user_action(path),
                    start,
                    None,
                    self.config.clone(),
                    self.native_enter_ownership.clone(),
                    self.win_size,
                );
                if editor.finished() {
                    self.push_toast("Cannot start Vim9 for this file", ToastKind::Warning);
                } else {
                    self.vim9_tabs.insert(id, editor);
                    return Some(
                        task.map(move |message| Message::EmbeddedVim(id, Box::new(message))),
                    );
                }
            }
            None => self.push_toast(
                "Could not read the full Codex file path",
                ToastKind::Warning,
            ),
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_keys_reject_repeat_modifiers_and_mismatched_text() {
        for (value, action) in [
            ("a", Action::Add),
            ("w", Action::Bundle),
            ("l", Action::Links),
            ("0", Action::Portable(None)),
            ("1", Action::Portable(Some(0))),
            ("8", Action::Portable(Some(7))),
            ("i", Action::Check),
            ("n", Action::Relocate),
            ("g", Action::Prune),
            ("u", Action::Undo),
            ("z", Action::Clear),
        ] {
            let key = Key::Character(value.into());
            assert_eq!(key_action(&key, Some(value), true, false), Some(action));
            assert_eq!(key_action(&key, Some(value), true, true), None);
            assert_eq!(key_action(&key, Some(value), false, false), None);
            assert_eq!(key_action(&key, Some("A"), true, false), None);
            assert_eq!(key_action(&key, Some("aw"), true, false), None);
        }
    }
}

#[cfg(test)]
mod sandbox_hover_tests {
    #[test]
    fn candidate_filter_accepts_only_complete_visible_prefixes() {
        for row in [
            "plain text",
            "sandbox:/mnt/other/x.md",
            "sandbox: /mnt/data/x.md",
            "sandbox:/mnt/dat",
            "ｓandbox:/mnt/data/a.md",
        ] {
            assert!(!super::sandbox_prefix(row.chars()), "{row}");
        }
        for row in [
            "☁️ 下载 sandbox:/mnt/data/a.csv",
            "ssandbox:/mnt/data/x.jpg",
        ] {
            assert!(super::sandbox_prefix(row.chars()), "{row}");
        }
    }
}
