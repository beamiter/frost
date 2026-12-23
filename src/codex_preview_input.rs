//! Keep the temporary path view and editor bound to the initiating PTY.
use super::codex_preview::{self, Action, Feedback, Poll, Preview, Queue, Resume, Target};
use super::{
    projected_live_grid_cell, vim9_ide, Frost, Message, MouseButton, MouseInput, Session, Task,
    TerminalAttachment, ToastKind,
};
use iced::keyboard::Key;
use jterm_core::vim9::Vim9EntryRequest;

#[derive(Default)]
pub(super) struct Input {
    pending: Option<Pending>,
    press: Option<(usize, Action)>,
    sandbox_press: Option<(usize, usize, usize, String)>,
}

struct Pending {
    ticket: TerminalAttachment,
    group: i32,
    preview: Preview,
    queue: Queue,
    stage: Stage,
}

enum Stage {
    ReadingPath,
    Restoring(Option<Target>),
}

// Consecutive Add presses in one pending request all refer to the same
// selection. Once captured, adding it again is idempotent. A clear, undo,
// copy or any other action ends the run, even on the same frame.
fn next_after_path(queue: &mut Queue, collected: bool) -> Option<Action> {
    loop {
        let action = queue.pop()?;
        if !collected || action != Action::Add {
            return Some(action);
        }
    }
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

    fn preview_context(&self) -> bool {
        let term = &self.terminal;
        !self.managed_remote
            && !self.transcript_read_only()
            && self.paste_order.is_empty()
            && term.is_alt_buffer_active()
            && term.codex_state.is_some()
            && term.scroll_offset == 0
            && term.preedit_text.is_empty()
    }

    fn preview_screen(&self) -> Option<String> {
        let term = &self.terminal;
        // During synchronized output the cursor can be briefly visible.
        // Only the complete frame can authorize a preview action.
        if !self.preview_context() || term.vt.sync_output.active || term.is_cursor_visible() {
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
        if session.terminal.vt.sync_output.active {
            return None;
        }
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
        // The temporary path page has different hints. Keep subsequent
        // shortcuts on the same attachment until the reader is visible.
        if action.queueable() && self.focused && self.terminal_input_active() {
            let session = self.sessions.get(self.active)?;
            if let Some(pending) = self.preview_input.pending.as_mut() {
                let valid = if !session.view_attachment.matches(&pending.ticket) {
                    false
                } else if session.terminal.vt.sync_output.active {
                    // Never inspect a partial grid. Only an existing verified
                    // transaction can hold keys until preview_output sees the
                    // next complete, focused frame on this same local PTY.
                    pending.preview.queueable()
                        && !pending.preview.action_timed_out()
                        && session.preview_context()
                        && codex_preview::foreground_codex(session.child_pid) == Some(pending.group)
                } else {
                    session
                        .preview_screen()
                        .is_some_and(|text| pending.preview.can_enqueue(&text, session.child_pid))
                };
                if valid {
                    if !pending.queue.push(action) {
                        self.push_toast("Codex preview queue full. Try again.", ToastKind::Warning);
                    }
                    return Some(Task::none());
                }
            }
        }
        let preview = self.preview_request(action)?;
        let session = &self.sessions[self.active];
        let ticket = session.view_attachment.input_ticket()?;
        let group = jterm_core::process::tty_foreground_pgid(session.master_fd)?;
        self.cancel_preview_request();
        Some(
            self.run_preview(Pending {
                ticket,
                group,
                preview,
                queue: Queue::default(),
                stage: Stage::ReadingPath,
            })
            .unwrap_or_else(Task::none),
        )
    }

    // Local actions run in FIFO order. Publish just the final clipboard
    // write from this frame, even if a later action only produced a notice.
    fn run_preview(&mut self, mut pending: Pending) -> Option<Task<Message>> {
        let mut clipboard = None;
        loop {
            let session = &mut self.sessions[self.active];
            let Some(feedback) = session.codex_collection.local(&pending.preview) else {
                if session.toggle_preview_path(pending.group) {
                    self.preview_input.pending = Some(pending);
                } else {
                    self.push_toast(
                        "Codex is busy. Try opening the file again.",
                        ToastKind::Warning,
                    );
                }
                break;
            };
            let kind = ToastKind::CodexPreview(session.id);
            match feedback {
                Feedback::Notice(message) => {
                    self.push_toast_for(
                        message.replace('\n', "  |  "),
                        kind,
                        std::time::Duration::from_secs(8),
                    );
                }
                Feedback::Copy { text, message } => {
                    self.push_toast(message, kind);
                    clipboard = Some(text);
                }
            }
            let Some(next) = pending
                .queue
                .pop()
                .and_then(|action| self.preview_request(action))
            else {
                break;
            };
            pending.preview = next;
        }
        clipboard.map(iced::clipboard::write)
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
                    self.preview_input.pending.as_ref().is_some_and(|pending| {
                        pending.preview.expired()
                            || !session.view_attachment.matches(&pending.ticket)
                    }) || self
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
        let pending = self.preview_input.pending.as_ref()?;
        let session = self.sessions.get(self.active)?;
        if session.terminal.vt.sync_output.active {
            return None;
        }
        if !self.focused
            || !self.terminal_input_active()
            || !session.view_attachment.matches(&pending.ticket)
        {
            self.cancel_preview_request();
            return None;
        }
        let mut pending = self.preview_input.pending.take()?;
        let screen = session.preview_screen()?;
        let target = match pending.stage {
            Stage::ReadingPath => match pending.preview.poll(&screen, session.child_pid) {
                Poll::Cancel => return None,
                Poll::Waiting => {
                    self.preview_input.pending = Some(pending);
                    return None;
                }
                Poll::Restore(target) => {
                    if !session.toggle_preview_path(pending.group) {
                        return None;
                    }
                    if pending.preview.queueable() {
                        pending.stage = Stage::Restoring(target);
                        self.preview_input.pending = Some(pending);
                        return None;
                    }
                    target
                }
            },
            Stage::Restoring(ref mut target) => {
                match pending.preview.restored(&screen, session.child_pid) {
                    Resume::Waiting => {
                        self.preview_input.pending = Some(pending);
                        return None;
                    }
                    Resume::Cancel => return None,
                    Resume::Ready => {
                        let target = target.take();
                        pending.stage = Stage::ReadingPath;
                        target
                    }
                }
            }
        };
        let session = &mut self.sessions[self.active];
        let id = session.id;
        let mut copy = None;
        let collected = matches!(target, Some(Target::Collect(_)));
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
                copy = Some(iced::clipboard::write(text));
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
        if let Some(next) = next_after_path(&mut pending.queue, collected)
            .and_then(|action| self.preview_request(action))
        {
            pending.preview = next;
            return self.run_preview(pending).or(copy);
        }
        copy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_collapse_identical_adds_after_a_verified_capture() {
        use Action::{Add, Bundle, Clear, Undo};
        let mut queue = Queue::default();
        for key in [Add, Add, Bundle, Add, Clear, Add, Add, Undo, Add] {
            assert!(queue.push(key));
        }
        assert_eq!(next_after_path(&mut queue, true), Some(Bundle));
        assert_eq!(queue.pop(), Some(Add));
        assert_eq!(next_after_path(&mut queue, true), Some(Clear));
        assert_eq!(queue.pop(), Some(Add));
        assert_eq!(next_after_path(&mut queue, false), Some(Add));
        assert_eq!(next_after_path(&mut queue, true), Some(Undo));
        assert_eq!(queue.pop(), Some(Add));
        assert!(queue.is_empty());
    }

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
