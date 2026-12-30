//! Keep the temporary path view and editor bound to the initiating PTY.
use super::codex_preview::{self, Action, Feedback, Poll, Preview, Queue, Resume, Target};
use super::{
    projected_live_grid_cell, vim9_ide, Frost, Message, MouseButton, MouseInput, Session, Task,
    TerminalAttachment, ToastKind,
};
use iced::keyboard::{key::Physical, Key};
use jterm_core::vim9::Vim9EntryRequest;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Input {
    held: Option<(TerminalAttachment, Vec<Physical>)>,
    pending: Option<Pending>,
    recent: Option<RecentPanel>,
    press: Option<(Press, bool)>,
    sandbox_press: Option<(Press, String)>,
}

// A pane can keep its numerical ID across detach and reattach, and two
// consecutive Codex jobs can paint the same link at the same location.
struct Press {
    ticket: TerminalAttachment,
    group: i32,
    cell: (usize, usize),
    at: Instant,
}

impl Press {
    fn capture(session: &Session, row: usize, col: usize) -> Option<Self> {
        Some(Self {
            ticket: session.view_attachment.input_ticket()?,
            group: codex_preview::foreground_codex(session.child_pid)?,
            cell: (row, col),
            at: Instant::now(),
        })
    }

    fn follows(&self, first: &Self) -> bool {
        self.ticket == first.ticket
            && self.group == first.group
            && self.cell == first.cell
            && self.at.saturating_duration_since(first.at) < Duration::from_millis(600)
    }
}

impl Input {
    pub(super) fn native_open_deadline(&self) -> Option<Instant> {
        let pending = self.pending.as_ref()?;
        let open = pending.native_open.as_ref()?;
        // The path may turn out to require an external viewer. Re-read the
        // core's original-gesture deadline after each path/reader transition.
        Some(open.next_wake(pending.preview.deadline()))
    }

    pub(super) fn native_open_tick(&mut self, due: Instant) {
        if let Some(open) = self.pending.as_mut().and_then(|p| p.native_open.as_mut()) {
            open.presentation_tick(due);
        }
    }

    pub(super) fn claim_key(&mut self, ticket: TerminalAttachment, key: Physical) {
        if let Some((owner, keys)) = &mut self.held {
            if *owner == ticket {
                if !keys.contains(&key) {
                    keys.push(key);
                }
                return;
            }
        }
        self.held = Some((ticket, vec![key]));
    }

    pub(super) fn release_key(&mut self, key: Physical) {
        if let Some((_, keys)) = &mut self.held {
            keys.retain(|held| *held != key);
            if keys.is_empty() {
                self.held = None;
            }
        }
    }

    pub(super) fn owns_repeat(&self, key: Physical) -> bool {
        self.held
            .as_ref()
            .is_some_and(|(_, keys)| keys.contains(&key))
    }
}

struct Pending {
    ticket: TerminalAttachment,
    group: i32,
    preview: Preview,
    // Both the editor and desktop targets may originate from the open
    // gesture. The path alone cannot distinguish it from edit or folder.
    native_open: Option<NativeOpen>,
    queue: Queue,
    stage: Stage,
    recheck: PathCheck,
}

impl Pending {
    fn native_timed_out(&self) -> bool {
        self.native_open.is_some() && self.preview.expired()
    }
}

// Only a matching presentation tick can consume the hint. An idle poll can
// run after the deadline without requesting a redraw. Advancing there would
// mark the queued tick stale and leave the hint invisible until timeout.
struct NativeOpen {
    hint_at: Option<Instant>,
}

impl NativeOpen {
    fn start(action: Action, now: Instant) -> Option<Self> {
        crate::codex_document::native_open(action).then(|| Self {
            hint_at: Some(now + Duration::from_millis(600)),
        })
    }

    // Use the same predicate at path verification and at final dispatch.
    // HTML opens in a separate WebKit viewer and keeps the shorter deadline.
    fn accepts(path: &Path) -> bool {
        !crate::codex_document::is_html(path)
    }

    fn next_wake(&self, deadline: Instant) -> Instant {
        self.hint_at.unwrap_or(deadline).min(deadline)
    }

    fn presentation_tick(&mut self, due: Instant) {
        if self.hint_at == Some(due) {
            self.hint_at = None;
        }
    }

    fn waiting(&self, now: Instant, deadline: Instant) -> bool {
        self.hint_at.is_none() && now < deadline
    }
}

fn timeout_owner(
    ticket: &TerminalAttachment,
    group: i32,
    current: Option<&TerminalAttachment>,
    foreground: Option<i32>,
    tty_group: Option<i32>,
) -> bool {
    current == Some(ticket) && foreground == Some(group) && tty_group == Some(group)
}

// A completed local command can be followed by Clear during the next
// synchronized redraw. Keep its panel identity only, never the excerpt,
// clipboard text or input bytes. This can defer Clear but cannot execute it.
struct RecentPanel {
    ticket: TerminalAttachment,
    group: i32,
    projection: super::ProjectionCallbackIdentity,
    panel: Preview,
}

impl RecentPanel {
    fn same_projection(
        captured: &super::ProjectionCallbackIdentity,
        current: &super::ProjectedViewport,
        resizing: bool,
    ) -> bool {
        !resizing
            && current.view_revision() != 0
            && current.unavailable().is_none()
            && *captured == super::ProjectionCallbackIdentity::capture(current)
    }

    fn current(&self, session: &Session) -> bool {
        !self.panel.action_timed_out()
            && session.view_attachment.attached()
            && session.view_attachment.matches(&self.ticket)
            && Self::same_projection(
                &self.projection,
                &session.projection,
                session.resize_repaint.is_some(),
            )
    }
}

enum Stage {
    Clearing,
    ContinueQueue,
    Opening(super::ProjectionKey),
    ReadingPath,
    Restoring(Option<Target>),
}

// A failed nonblocking write can leave the path page open with no further
// PTY output to wake us. Only schedule a recheck, never a deferred key.
// A token belongs to one attempt on one pending attachment.
#[derive(Default)]
struct PathCheck {
    attempts: u8,
    wake: Option<Arc<()>>,
}

impl PathCheck {
    fn arm(&mut self) -> Option<Arc<()>> {
        if self.wake.is_some() || self.attempts >= 3 {
            return None;
        }
        self.attempts += 1;
        let token = Arc::new(());
        self.wake = Some(token.clone());
        Some(token)
    }

    fn accept(&mut self, token: &Arc<()>) -> bool {
        if self
            .wake
            .as_ref()
            .is_some_and(|wake| Arc::ptr_eq(wake, token))
        {
            self.wake = None;
            return true;
        }
        false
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
    fn preview_key(&self, group: i32, byte: u8) -> bool {
        self.chat_backlog().is_some_and(|queue| queue.is_empty())
            && self.pty_is_alive()
            && self
                .pty
                .try_write_control_byte(byte, |current| current == group)
    }

    fn preview_style(&self, row: usize, col: usize) -> Option<(bool, bool, bool)> {
        let cell = self.terminal.vt.screen.grid.row_slice(row)?.get(col)?;
        Some((
            cell.flags.dim(),
            cell.background != crate::terminal::Color::Default,
            cell.flags.inverse(),
        ))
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

    pub(super) fn preview_hints(&self) -> Vec<crate::codex_hints::Hint> {
        // Mirror preview_screen's admission rules, but only read the few
        // projected rows needed for the footer. Never synthesize an input.
        let term = &self.terminal;
        if !self.preview_context()
            || term.vt.sync_output.active
            || term.is_cursor_visible()
            || term.has_text_selection()
            || self.presentation_held()
            || !self.view_attachment.attached()
        {
            return Vec::new();
        }
        let grid = self.projection.row_view();
        if !grid
            .first()
            .is_some_and(|row| row.iter().any(|cell| cell.character == '×'))
        {
            return Vec::new();
        }
        let hints = crate::codex_hints::hints(grid[0].len(), grid.len(), |row| {
            grid[row]
                .iter()
                .map(|cell| {
                    if cell.flags.concealed() || cell.flags.wide_continuation() {
                        '�'
                    } else {
                        cell.character
                    }
                })
                .collect()
        });
        if !hints.is_empty() && codex_preview::foreground_codex(self.child_pid).is_none() {
            return Vec::new();
        }
        hints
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
        if !grid
            .row_slice(0)?
            .iter()
            .any(|cell| cell.character == '×' || (action == Action::Edit && cell.character == '+'))
        {
            return None;
        }
        let mut preview = Preview::begin_with_viewer(
            &session.preview_screen()?,
            session.child_pid,
            action,
            NativeOpen::accepts,
        )?;
        preview
            .capture(|row, col| session.preview_style(row, col))
            .then_some(preview)
    }

    pub(super) fn begin_preview_open(&mut self, action: Action) -> Option<Task<Message>> {
        self.preview_input.press = None;
        self.preview_input.sandbox_press = None;
        let recent = self.preview_input.recent.take();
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
            } else if action == Action::Clear && session.terminal.vt.sync_output.active {
                // Ordinary chat keys must stay on the normal route. Only a
                // recent verified panel on the retained projection can wait.
                let prior = recent?;
                if prior.current(session)
                    && session.preview_context()
                    && codex_preview::foreground_codex(session.child_pid) == Some(prior.group)
                    && jterm_core::process::tty_foreground_pgid(session.master_fd)
                        == Some(prior.group)
                {
                    self.preview_input.pending = Some(Pending {
                        ticket: prior.ticket,
                        group: prior.group,
                        preview: prior.panel,
                        native_open: None,
                        queue: Queue::default(),
                        stage: Stage::Clearing,
                        recheck: PathCheck::default(),
                    });
                    return Some(Task::none());
                }
            }
        }
        // A new gesture cannot overwrite an outstanding path toggle. The
        // ordinary input route cancels the old request if we decline it.
        if self.preview_input.pending.is_some() {
            return None;
        }
        let preview = self.preview_request(action)?;
        let session = &self.sessions[self.active];
        let ticket = session.view_attachment.input_ticket()?;
        let group = jterm_core::process::tty_foreground_pgid(session.master_fd)?;
        // The native write fence must name the same Codex process that
        // authorized the frame, even if the job changed between probes.
        if !preview.matches_foreground(group) {
            return None;
        }
        self.cancel_preview_request();
        Some(
            self.run_preview(
                Pending {
                    ticket,
                    group,
                    preview,
                    native_open: NativeOpen::start(action, Instant::now()),
                    queue: Queue::default(),
                    stage: Stage::ReadingPath,
                    recheck: PathCheck::default(),
                },
                None,
            )
            .unwrap_or_else(Task::none),
        )
    }

    // Local actions run in FIFO order. Publish just the final clipboard
    // write from this frame, even if a later action only produced a notice.
    fn run_preview(
        &mut self,
        mut pending: Pending,
        mut clipboard: Option<String>,
    ) -> Option<Task<Message>> {
        let tick = Instant::now();
        let mut completed = 0;
        let next_task = loop {
            if !pending.preview.matches_foreground(pending.group) {
                break None;
            }
            let session = &mut self.sessions[self.active];
            let Some(feedback) = session.codex_collection.local(&pending.preview) else {
                break self.open_preview_path(pending);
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
            completed += 1;
            if !pending.queue.is_empty() && Queue::yield_frame(completed, tick.elapsed()) {
                // This wake owns no input. New gestures join the same FIFO,
                // and preview_output revalidates the reader before resuming.
                pending.stage = Stage::ContinueQueue;
                pending.recheck = PathCheck::default();
                break self.schedule_path_check(pending);
            }
            if let Some(action) = pending.queue.pop() {
                let Some(next) = self.preview_request(action) else {
                    break None;
                };
                pending.preview = next;
                continue;
            }
            // Local feedback consumed the body. Keep only the panel identity.
            self.preview_input.recent = Some(RecentPanel {
                ticket: pending.ticket,
                group: pending.group,
                projection: super::ProjectionCallbackIdentity::capture(
                    &self.sessions[self.active].projection,
                ),
                panel: pending.preview,
            });
            break None;
        };
        match (next_task, clipboard) {
            (Some(task), Some(text)) => Some(Task::batch([iced::clipboard::write(text), task])),
            (task, None) => task,
            (None, Some(text)) => Some(iced::clipboard::write(text)),
        }
    }

    pub(super) fn sandbox_mouse(
        &mut self,
        id: usize,
        input: MouseInput,
    ) -> Option<std::path::PathBuf> {
        let candidate = |this: &Self, row, col| -> Option<(Press, String)> {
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
                || projected_live_grid_cell(&session.terminal, &session.projection, row, col)
                    != Some((col, row))
            {
                return None;
            }
            let uri = sandbox_uri(&session.projection, row, col)?;
            Some((Press::capture(session, row, col)?, uri))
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
                self.preview_input.sandbox_press = candidate(self, row, col);
            }
            MouseInput::Release {
                button: MouseButton::Left,
                row,
                col,
            } => {
                if let Some((first, uri)) = self.preview_input.sandbox_press.take() {
                    if candidate(self, row, col)
                        .is_some_and(|(current, link)| current.follows(&first) && link == uri)
                    {
                        match crate::codex_document::artifact(&uri) {
                            Ok(path) => return Some(path),
                            Err(error) => self.push_toast(error.to_string(), ToastKind::Warning),
                        }
                    }
                }
            }
            MouseInput::Drag { .. } | MouseInput::Press { .. } | MouseInput::Wheel { .. } => {
                self.preview_input.sandbox_press = None
            }
            _ => {}
        }
        None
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
                    self.preview_input.press =
                        Some((Press::capture(session, row, col)?, count == 2));
                    return Some(Task::none());
                }
            }
            MouseInput::Release {
                button: MouseButton::Left,
                row,
                col,
            } => {
                let session = self.sessions.get(self.active).filter(|s| s.id == id)?;
                if let Some((first, double)) = self.preview_input.press.take() {
                    if Press::capture(session, row, col)
                        .is_some_and(|current| current.follows(&first))
                    {
                        let task = self.begin_preview_open(Action::Click { row, col, double });
                        return Some(task.unwrap_or_else(Task::none));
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
        self.preview_input.press = None;
        self.preview_input.sandbox_press = None;
        self.preview_input.pending = None;
        self.preview_input.recent = None;
    }

    pub(super) fn clear_stale_preview(&mut self) {
        self.expire_native_open();
        if self.preview_input.recent.as_ref().is_some_and(|recent| {
            !self.focused
                || !self.terminal_input_active()
                || self
                    .sessions
                    .get(self.active)
                    .is_none_or(|session| !recent.current(session))
        }) {
            self.preview_input.recent = None;
        }
        if self.preview_input.held.as_ref().is_some_and(|(owner, _)| {
            !self.focused
                || !self.terminal_input_active()
                || self
                    .sessions
                    .get(self.active)
                    .is_none_or(|session| !session.view_attachment.matches(owner))
        }) {
            self.preview_input.held = None;
        }
        if (self.preview_input.pending.is_some()
            || self.preview_input.press.is_some()
            || self.preview_input.sandbox_press.is_some())
            && (!self.focused
                || !self.terminal_input_active()
                || self.sessions.get(self.active).is_none_or(|session| {
                    self.preview_input.pending.as_ref().is_some_and(|pending| {
                        pending.preview.expired()
                            || !session.view_attachment.matches(&pending.ticket)
                            || (matches!(pending.stage, Stage::Clearing)
                                && (pending.preview.action_timed_out()
                                    || session.resize_repaint.is_some()
                                    || !session.preview_context()))
                    }) || self
                        .preview_input
                        .press
                        .as_ref()
                        .is_some_and(|(press, _)| !session.view_attachment.matches(&press.ticket))
                        || self
                            .preview_input
                            .sandbox_press
                            .as_ref()
                            .is_some_and(|(press, _)| {
                                !session.view_attachment.matches(&press.ticket)
                            })
                }))
        {
            self.preview_input = Input::default();
        }
    }

    fn native_open_owner(&self, pending: &Pending) -> Option<usize> {
        self.sessions
            .get(self.active)
            .filter(|session| {
                self.focused
                    && self.terminal_input_active()
                    && session.preview_context()
                    && timeout_owner(
                        &pending.ticket,
                        pending.group,
                        session.view_attachment.input_ticket().as_ref(),
                        codex_preview::foreground_codex(session.child_pid),
                        jterm_core::process::tty_foreground_pgid(session.master_fd),
                    )
            })
            .map(|session| session.id)
    }

    pub(super) fn waiting_for_codex_path(&self) -> bool {
        self.preview_input.pending.as_ref().is_some_and(|pending| {
            pending
                .native_open
                .as_ref()
                .is_some_and(|open| open.waiting(Instant::now(), pending.preview.deadline()))
                && self.native_open_owner(pending).is_some()
        })
    }

    // No PTY input is sent on expiry. In particular, a late path page is
    // not proof that it is still safe to toggle it or launch a viewer.
    fn expire_native_open(&mut self) {
        if let Some(pending) = self.preview_input.pending.take_if(|p| p.native_timed_out()) {
            self.notify_native_timeout(&pending);
        }
    }

    fn notify_native_timeout(&mut self, pending: &Pending) {
        if let Some(id) = self.native_open_owner(pending) {
            self.push_toast_for(
                "Codex preview timed out. If the path is visible, press Esc. Focus the file and press o to retry.",
                ToastKind::CodexPreview(id),
                Duration::from_secs(6),
            );
        }
    }

    fn schedule_path_check(&mut self, mut pending: Pending) -> Option<Task<Message>> {
        let session = self.sessions.get(self.active)?;
        if !pending.preview.queueable()
            || jterm_core::process::tty_foreground_pgid(session.master_fd) != Some(pending.group)
        {
            return None;
        }
        let token = pending.recheck.arm()?;
        self.preview_input.pending = Some(pending);
        Some(Task::perform(
            async move {
                tokio::time::sleep(Duration::from_millis(12)).await;
                token
            },
            Message::RecheckPreviewPath,
        ))
    }

    fn open_preview_path(&mut self, mut pending: Pending) -> Option<Task<Message>> {
        let session = self.sessions.get(self.active)?;
        if session.preview_key(pending.group, pending.preview.initial_byte()) {
            pending.stage = Stage::ReadingPath;
            pending.recheck = PathCheck::default();
            self.preview_input.pending = Some(pending);
            return None;
        }
        // No byte was accepted. Refuse to follow a different input or any
        // change to the original selection while waiting for the writer.
        if session.chat_backlog().is_some_and(|q| q.is_empty()) && session.pty_is_alive() {
            pending.stage = Stage::Opening(session.projection.key());
            if let Some(task) = self.schedule_path_check(pending) {
                return Some(task);
            }
        }
        self.push_toast(
            "Codex is busy. Try opening the file again.",
            ToastKind::Warning,
        );
        None
    }

    pub(super) fn recheck_preview_path(&mut self, token: Arc<()>) -> Option<Task<Message>> {
        if !self.preview_input.pending.as_mut()?.recheck.accept(&token) {
            return None;
        }
        self.preview_output()
    }

    // A synchronized-output watchdog can publish without a final PTY
    // chunk. Both paths must verify the complete frame and live attachment.
    pub(super) fn preview_output(&mut self) -> Option<Task<Message>> {
        self.expire_native_open();
        let pending = self.preview_input.pending.as_ref()?;
        let session = self.sessions.get(self.active)?;
        if session.presentation_held() || pending.recheck.wake.is_some() {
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
            Stage::Clearing | Stage::ContinueQueue => {
                if jterm_core::process::tty_foreground_pgid(session.master_fd)
                    != Some(pending.group)
                    || pending.preview.restored(&screen, session.child_pid) != Resume::Ready
                {
                    return None;
                }
                // Rebuild from the complete live grid. Later copies stay
                // behind this action in the existing per-request FIFO.
                let action = if matches!(pending.stage, Stage::Clearing) {
                    Action::Clear
                } else {
                    pending.queue.pop()?
                };
                pending.preview = self.preview_request(action)?;
                pending.recheck = PathCheck::default();
                return self.run_preview(pending, None);
            }
            Stage::Opening(ref original) => {
                if !self.active_projection_interaction_allowed()
                    || *original != session.projection.key()
                    || pending.preview.restored(&screen, session.child_pid) != Resume::Ready
                {
                    return None;
                }
                return self.open_preview_path(pending);
            }
            Stage::ReadingPath => {
                let result = pending
                    .preview
                    .poll(&screen, session.child_pid, |row, col| {
                        session.preview_style(row, col)
                    });
                // Resolving a path outside the inspector can shorten the
                // deadline during poll. Surface the timeout without typing p.
                if pending.native_timed_out() {
                    self.notify_native_timeout(&pending);
                    return None;
                }
                match result {
                    Poll::ShowPath => return self.open_preview_path(pending),
                    Poll::Cancel => return None,
                    Poll::Waiting => {
                        self.preview_input.pending = Some(pending);
                        return None;
                    }
                    Poll::Restore(target) => {
                        if !session.preview_key(pending.group, b'p') {
                            // poll() verified the exact path page and foreground
                            // owner. Do both checks again before every attempt.
                            if let Some(task) = self.schedule_path_check(pending) {
                                return Some(task);
                            }
                            self.push_toast(
                                "Could not close the Codex path view. Press Esc to return.",
                                ToastKind::Warning,
                            );
                            return None;
                        }
                        // A successful write alone cannot authorize a focus
                        // change. Observe the reader again before opening Vim.
                        pending.stage = Stage::Restoring(target);
                        self.preview_input.pending = Some(pending);
                        return None;
                    }
                }
            }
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
            Some(Target::System(path) | Target::Vim(path, _))
                if pending.native_open.is_some() && NativeOpen::accepts(&path) =>
            {
                return Some(self.preview_codex_document(id, &path));
            }
            Some(Target::System(path)) => {
                if let Err(error) =
                    codex_preview::open_system(&path, codex_preview::ZoomProfile::Steps)
                {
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
                copy = Some(text);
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
                "Could not read the full Codex file path. Widen the file pane and try again.",
                ToastKind::Warning,
            ),
        }
        if let Some(next) = pending
            .queue
            .pop_after_capture(collected)
            .and_then(|action| self.preview_request(action))
        {
            pending.preview = next;
            pending.recheck = PathCheck::default();
            return self.run_preview(pending, copy);
        }
        if collected {
            // The Add preview can contain source fragments. Build a fresh
            // header-only identity on the verified, restored panel instead.
            let session = &self.sessions[self.active];
            if let Some(panel) = Preview::begin(&screen, session.child_pid, Action::Check) {
                self.preview_input.recent = Some(RecentPanel {
                    ticket: pending.ticket,
                    group: pending.group,
                    projection: super::ProjectionCallbackIdentity::capture(&session.projection),
                    panel,
                });
            }
        }
        copy.map(iced::clipboard::write)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_open_timeout_cannot_follow_focus_detach_or_new_job() {
        let view = |generation| TerminalAttachment {
            session: "codex".into(),
            epoch: 7,
            generation,
        };
        let current = view(1);
        let replaced = view(2);
        let allowed = |ticket, fg, tty| timeout_owner(&current, 42, ticket, fg, tty);
        assert!(allowed(Some(&current), Some(42), Some(42)));
        assert!(!allowed(None, Some(42), Some(42)));
        assert!(!allowed(Some(&replaced), Some(42), Some(42)));
        assert!(!allowed(Some(&current), Some(43), Some(42)));
        assert!(!allowed(Some(&current), Some(42), None));
    }

    #[test]
    fn native_open_hint_wakes_once_without_extending_the_timeout() {
        let start = Instant::now();
        let hint = start + Duration::from_millis(600);
        let deadline = start + Preview::NATIVE_WAIT;
        let mut open = NativeOpen::start(Action::Open, start).unwrap();
        assert_eq!(open.next_wake(deadline), hint);
        open.presentation_tick(hint - Duration::from_millis(1));
        assert!(!open.waiting(hint, deadline));
        assert_eq!(open.next_wake(deadline), hint);
        open.presentation_tick(hint);
        assert!(open.waiting(hint, deadline));
        assert_eq!(open.next_wake(deadline), deadline);
        open.presentation_tick(hint + Duration::from_millis(40));
        assert_eq!(open.next_wake(deadline), deadline);
        assert!(!open.waiting(deadline, deadline));
    }

    #[test]
    fn native_open_hint_survives_idle_poll_after_deadline_until_matching_tick() {
        let start = Instant::now();
        let deadline = start + Preview::NATIVE_WAIT;
        let mut open = NativeOpen::start(Action::Open, start).unwrap();
        let queued = open.next_wake(deadline);
        let now = queued + Duration::from_millis(5);
        // An idle poll or unrelated wake must leave the queued tick current.
        assert!(!open.waiting(now, deadline));
        open.presentation_tick(now);
        assert_eq!(open.next_wake(deadline), queued);
        assert!(!open.waiting(now, deadline));
        open.presentation_tick(queued);
        assert!(open.waiting(now, deadline));
        assert_eq!(open.next_wake(deadline), deadline);
    }

    #[test]
    fn native_open_hint_rejects_other_actions_and_expired_wakes() {
        let start = Instant::now();
        for action in [Action::Add, Action::Clear, Action::Edit, Action::Folder] {
            assert!(NativeOpen::start(action, start).is_none());
        }
        let title = Action::Click {
            row: 0,
            col: 3,
            double: true,
        };
        let mut open = NativeOpen::start(title, start).unwrap();
        let deadline = start + Preview::NATIVE_WAIT;
        let late = deadline + Duration::from_millis(1);
        open.presentation_tick(late);
        assert!(!open.waiting(late, deadline));
    }

    #[test]
    fn native_open_follows_shortened_deadline_for_external_paths() {
        let start = Instant::now();
        let mut open = NativeOpen::start(Action::Open, start).unwrap();
        let native = start + Preview::NATIVE_WAIT;
        let external = start + Duration::from_secs(2);
        let delayed = start + Duration::from_secs(3);
        open.presentation_tick(open.next_wake(native));
        assert_eq!(open.next_wake(native), native);
        assert!(open.waiting(delayed, native));
        // Learning the path must shorten the existing timer, not reset it.
        assert_eq!(open.next_wake(external), external);
        assert!(!open.waiting(delayed, external));
        for path in ["file.HTML", "index.htm", "reader.Xhtml"] {
            assert!(!NativeOpen::accepts(Path::new(path)));
        }
        for path in ["source.rs", "flight.cbz", "README"] {
            assert!(NativeOpen::accepts(Path::new(path)));
        }
    }

    #[test]
    fn click_release_requires_the_same_attachment_job_cell_and_short_delay() {
        let now = Instant::now();
        let press = |generation, group, cell, ms| Press {
            ticket: TerminalAttachment {
                session: "codex".into(),
                epoch: 7,
                generation,
            },
            group,
            cell,
            at: now + Duration::from_millis(ms),
        };
        let first = press(1, 42, (2, 7), 0);
        assert!(press(1, 42, (2, 7), 599).follows(&first));
        assert!(!press(1, 42, (2, 7), 600).follows(&first));
        assert!(!press(2, 42, (2, 7), 50).follows(&first));
        assert!(!press(1, 43, (2, 7), 50).follows(&first));
        assert!(!press(1, 42, (2, 8), 50).follows(&first));
    }

    #[test]
    fn redraw_clear_requires_the_verified_projection_and_excludes_resize() {
        use crate::{
            ProjectionCallbackIdentity, ProjectionPolicy, ProjectionViewState, TerminalState,
        };
        let mut terminal = TerminalState::new(40, 10);
        let policy = ProjectionPolicy::new();
        let mut state = ProjectionViewState::default();
        terminal.process_input(b"\x1b[?1049h\x1b[?25lverified");
        let retained = terminal.get_projected_viewport_with_state(false, &policy, &mut state);
        let prior = ProjectionCallbackIdentity::capture(&retained);
        terminal.process_input(b"\x1b[?2026h\rpartial");
        assert!(terminal.vt.sync_output.active);
        assert!(RecentPanel::same_projection(&prior, &retained, false));
        assert!(!RecentPanel::same_projection(&prior, &retained, true));
        let mut replacement = prior.clone();
        replacement.view_revision = replacement.view_revision.wrapping_add(1);
        assert!(!RecentPanel::same_projection(
            &replacement,
            &retained,
            false
        ));
        terminal.process_input(b"\rchanged\x1b[?2026l");
        let updated = terminal.get_projected_viewport_with_state(false, &policy, &mut state);
        assert!(!RecentPanel::same_projection(&prior, &updated, false));
    }

    #[test]
    fn only_held_preview_keys_on_the_same_attachment_own_repeats() {
        use iced::keyboard::key::Code;
        let mut input = Input::default();
        let view = |generation| TerminalAttachment {
            session: "codex".into(),
            epoch: 7,
            generation,
        };
        let undo = Physical::Code(Code::KeyU);
        let add = Physical::Code(Code::KeyA);
        assert!(!input.owns_repeat(undo));
        input.claim_key(view(1), undo);
        input.claim_key(view(1), add);
        input.release_key(add);
        assert!(input.owns_repeat(undo));
        assert!(!input.owns_repeat(add));
        input.claim_key(view(2), add);
        assert!(!input.owns_repeat(undo));
        input.release_key(add);
        assert!(input.held.is_none());
    }

    #[test]
    fn restore_wake_is_bounded_single_use_and_cannot_cross_requests() {
        let mut check = PathCheck::default();
        let old = PathCheck::default().arm().unwrap();
        for _ in 0..3 {
            let token = check.arm().unwrap();
            assert!(check.arm().is_none());
            assert!(!check.accept(&old));
            assert!(check.accept(&token));
            assert!(!check.accept(&token));
        }
        assert!(check.arm().is_none());
    }

    #[test]
    fn only_collapse_identical_adds_after_a_verified_capture() {
        use Action::{Add, Bundle, Clear, Undo};
        let mut queue = Queue::default();
        for key in [Add, Add, Bundle, Add, Clear, Add, Add, Undo, Add] {
            assert!(queue.push(key));
        }
        assert_eq!(queue.pop_after_capture(true), Some(Bundle));
        assert_eq!(queue.pop(), Some(Add));
        assert_eq!(queue.pop_after_capture(true), Some(Clear));
        assert_eq!(queue.pop(), Some(Add));
        assert_eq!(queue.pop_after_capture(false), Some(Add));
        assert_eq!(queue.pop_after_capture(true), Some(Undo));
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
            ("9", Action::Merge),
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
