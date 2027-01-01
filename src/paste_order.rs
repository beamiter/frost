//! Preserve terminal input order across asynchronous native clipboard reads.
//! Each request owns the encoded input between it and the next request.
//! Shortcuts, focus changes and protocol replies remain live in the meantime.
use super::keyboard_reports::Reports;
use super::{
    Frost, Message, PastePolicy, Session, Task, TerminalAttachment, ToastKind,
    UnbracketedMultiline, MAX_PTY_WRITE_QUEUE_BYTES,
};
use iced::keyboard::{
    key::{Code, Named, Physical},
    Key,
};
use jterm_core::ssh_image::{self, Target};
use std::{collections::VecDeque, sync::Arc};

const MAX_READS: usize = 8;

#[derive(Debug, Clone)]
pub(super) enum Payload {
    Text(String),
    RemoteImage {
        keyboard: (u16, u64),
        target: Box<Target>,
        path: String,
    },
    Failed(String),
    CodexImage {
        keyboard: (u16, u64),
    },
}

impl Payload {
    fn len(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::RemoteImage { path, .. } => path.len(),
            Self::CodexImage { .. } | Self::Failed(_) => 0,
        }
    }
}

fn image_only(types: &str) -> bool {
    let mut image = false;
    for mime in types.lines().map(str::trim) {
        match mime {
            "image/png" | "image/jpeg" | "image/webp" | "image/bmp" | "image/gif" => image = true,
            "TARGETS" | "MULTIPLE" | "TIMESTAMP" | "SAVE_TARGETS" | "" => {}
            // GTK advertises these icon and WebP aliases alongside PNG.
            "application/ico" | "text/ico" | "audio/x-riff" => {}
            _ if mime.starts_with("image/") => {}
            _ => return false,
        }
    }
    image
}

// Iced only asks for plain text. On an empty text read in fullscreen Codex,
// inspect the MIME offer, never request the clipboard's binary payload.
fn clipboard_image_only() -> bool {
    use std::{
        io::Read,
        process::{Command, Stdio},
    };
    const LIMIT: u64 = 32 * 1024;
    let mut command = Command::new("timeout");
    command.args(["-k", "0.2s", "1s"]);
    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|s| !s.is_empty()) {
        command.args(["wl-paste", "--list-types"]);
    } else {
        command.args(["xclip", "-selection", "clipboard", "-t", "TARGETS", "-o"]);
    }
    let Ok(mut child) = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let mut types = String::new();
    let result = child
        .stdout
        .take()
        .unwrap()
        .take(LIMIT + 1)
        .read_to_string(&mut types);
    child.wait().is_ok_and(|s| s.success())
        && result.is_ok()
        && types.len() <= LIMIT as usize
        && image_only(&types)
}

struct Read {
    token: Arc<()>,
    _task: iced::task::Handle,
    // Outer None means still pending. Some(None) is a failed native read.
    result: Option<Option<Payload>>,
    following: Vec<u8>,
    docked_submit: bool,
    before: Reports,
    releases: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Queue {
    reads: VecDeque<Read>,
    bytes: usize,
    overflow: bool,
}

impl Queue {
    pub(super) fn is_empty(&self) -> bool {
        self.reads.is_empty()
    }

    pub(super) fn cancel(&mut self) {
        if !self.is_empty() {
            *self = Self::default();
        }
    }

    fn start(
        &mut self,
        view: TerminalAttachment,
        read: Task<Option<Payload>>,
        before: &Reports,
    ) -> Task<Message> {
        if self.reads.len() == MAX_READS || self.overflow {
            self.overflow = true;
            return Task::none();
        }
        let token = Arc::new(());
        let request = token.clone();
        // A dropped oneshot sender produces no output. Collect even that case
        // into one completion so a cancelled backend cannot strand input.
        let (task, handle) = read
            .collect()
            .map(move |mut replies| {
                Message::Pasted(view.clone(), request.clone(), replies.pop().flatten())
            })
            .abortable();
        self.reads.push_back(Read {
            token,
            _task: handle.abort_on_drop(),
            result: None,
            following: Vec::new(),
            docked_submit: false,
            before: before.clone(),
            releases: Vec::new(),
        });
        task
    }

    pub(super) fn defer(&mut self, data: &[u8]) -> bool {
        let Some(read) = self.reads.back_mut() else {
            return false;
        };
        if self.overflow || data.len() > MAX_PTY_WRITE_QUEUE_BYTES - self.bytes {
            self.overflow = true;
            return false;
        }
        read.following.extend_from_slice(data);
        self.bytes += data.len();
        true
    }

    pub(super) fn defer_docked_submit(&mut self) {
        if let Some(read) = self.reads.back_mut() {
            read.docked_submit = true;
        }
    }

    /// A failed read drops all following presses. Preserve releases only for
    /// keys the application already saw, such as Ctrl and Shift of Ctrl+Shift+V.
    pub(super) fn record_release(&mut self, key: &Key, physical: Physical, bytes: &[u8]) {
        for read in &mut self.reads {
            if read.before.take(physical).is_some()
                && !matches!(key, Key::Named(Named::Enter))
                && !matches!(physical, Physical::Code(Code::Enter | Code::NumpadEnter))
            {
                read.releases.extend_from_slice(bytes);
            }
        }
    }

    fn complete(&mut self, token: &Arc<()>, text: Option<Payload>) -> bool {
        let Some(read) = self.reads.iter_mut().find(|r| Arc::ptr_eq(&r.token, token)) else {
            return false;
        };
        if read.result.is_some() {
            return false;
        }
        let text = text.filter(|s| s.len() <= MAX_PTY_WRITE_QUEUE_BYTES - self.bytes);
        self.bytes += text.as_ref().map_or(0, Payload::len);
        read.result = Some(text);
        true
    }

    fn pop_ready(&mut self) -> Option<Read> {
        self.reads.front()?.result.as_ref()?;
        let read = self.reads.pop_front()?;
        self.bytes -= read.following.len() + read.result.as_ref()?.as_ref().map_or(0, Payload::len);
        Some(read)
    }
}

fn ssh_paste(target: Target, keyboard: (u16, u64), physical: bool) -> Task<Option<Payload>> {
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || {
                let image = match ssh_image::read_clipboard()? {
                    Some(image) => image,
                    None if physical => return Ok(Payload::CodexImage { keyboard }),
                    None => return Err("No image on the clipboard".into()),
                };
                let path = target.upload(&image)?;
                Ok(Payload::RemoteImage {
                    keyboard,
                    target: Box::new(target),
                    path,
                })
            })
            .await
            .unwrap_or_else(|_| Err("SSH image worker stopped".into()))
        },
        |r| Some(r.unwrap_or_else(Payload::Failed)),
    )
}

impl Session {
    pub(super) fn remote_image_target(&self) -> Option<Target> {
        self.terminal.codex_state?;
        self.terminal
            .is_bracketed_paste_enabled()
            .then(|| Target::observe(self.child_pid))?
    }

    pub(super) fn paste_ssh_image(&mut self, target: Target, reports: &Reports) -> Task<Message> {
        let read = ssh_paste(target, self.terminal.keyboard_report_state(), true);
        self.request_paste(read, reports)
    }

    pub(super) fn request_clipboard_paste(&mut self, reports: &Reports) -> Task<Message> {
        let keyboard = self
            .terminal
            .codex_state
            .map(|_| self.terminal.keyboard_report_state());
        let remote = self.remote_image_target();
        let read = iced::clipboard::read().then(move |text| {
            if let Some(keyboard) = keyboard.filter(|_| text.as_deref().is_none_or(str::is_empty)) {
                if let Some(target) = remote.clone() {
                    return ssh_paste(target, keyboard, false);
                }
                return Task::perform(
                    async {
                        tokio::task::spawn_blocking(clipboard_image_only)
                            .await
                            .unwrap_or(false)
                    },
                    move |image| image.then_some(Payload::CodexImage { keyboard }),
                );
            }
            Task::done(text.map(Payload::Text))
        });
        self.request_paste(read, reports)
    }

    pub(super) fn request_paste(
        &mut self,
        read: Task<Option<Payload>>,
        reports: &Reports,
    ) -> Task<Message> {
        let Some(view) = self.view_attachment.input_ticket() else {
            return Task::none();
        };
        self.paste_order.start(view, read, reports)
    }
}

impl Frost {
    pub(super) fn finish_paste(
        &mut self,
        view: &TerminalAttachment,
        request: &Arc<()>,
        text: Option<Payload>,
    ) {
        if !self.focused || !self.terminal_input_active() {
            return;
        }
        let Some(session) = self.sessions.get_mut(self.active) else {
            return;
        };
        if !session.view_attachment.attached()
            || !session.view_attachment.matches(view)
            || !session.paste_order.complete(request, text)
        {
            return;
        }

        // No other events run inside this reducer. Temporarily moving the FIFO
        // out lets the original paste/keyboard writers recheck actor admission.
        let id = session.id;
        let mut queue = std::mem::take(&mut session.paste_order);
        while let Some(mut read) = queue.pop_ready() {
            if queue.overflow {
                self.push_toast("Paste cancelled: input queue is full", ToastKind::Warning);
            } else if self.deliver_paste(id, &mut read) {
                continue;
            }
            let session = &mut self.sessions[self.active];
            let (_, generation) = session.terminal.keyboard_report_state();
            if self
                .keyboard_reports
                .rollback_paste(&read.before, generation)
                && !read.releases.is_empty()
            {
                session.write_pty(&read.releases);
            }
            return;
        }
        self.sessions[self.active].paste_order = queue;
    }

    fn deliver_paste(&mut self, id: usize, read: &mut Read) -> bool {
        match read.result.take().flatten() {
            Some(Payload::Failed(reason)) => {
                self.push_toast(reason, ToastKind::Warning);
                return false;
            }
            Some(Payload::RemoteImage {
                keyboard,
                target,
                path,
            }) => {
                let session = &self.sessions[self.active];
                if session.terminal.keyboard_report_state() != keyboard
                    || session.remote_image_target().as_ref() != Some(target.as_ref())
                {
                    self.push_toast("SSH image paste target changed", ToastKind::Warning);
                    return false;
                }
                if !self.deliver_text(id, &path) {
                    return false;
                }
            }
            Some(Payload::CodexImage { keyboard }) => {
                let session = &mut self.sessions[self.active];
                if session.terminal.codex_state.is_none()
                    || keyboard != session.terminal.keyboard_report_state()
                    || !session.write_pty(&jterm_engine::input::codex_image_paste(keyboard.0))
                {
                    self.push_toast("Image paste cancelled", ToastKind::Warning);
                    return false;
                }
            }
            Some(Payload::Text(text)) if !text.is_empty() => {
                if !self.deliver_text(id, &text) {
                    return false;
                }
            }
            _ => {
                self.push_toast(
                    "Paste cancelled: clipboard text unavailable",
                    ToastKind::Warning,
                );
                return false;
            }
        }
        let session = &mut self.sessions[self.active];
        if !read.following.is_empty() && !session.write_pty(&read.following) {
            self.push_toast("Input after paste was rejected", ToastKind::Warning);
            return false;
        }
        if read.docked_submit {
            session.note_docked_submit(self.config.effective_terminal_mode());
            session.refresh();
        }
        true
    }

    fn deliver_text(&mut self, id: usize, text: &str) -> bool {
        let text = match crate::review_text::sanitize_prompt_payload(
            text,
            MAX_PTY_WRITE_QUEUE_BYTES,
        ) {
            Ok(text) => text,
            Err(error) => {
                self.push_toast(
                    format!("Paste rejected: this build has no safe Unicode-risk confirmation ({error})"),
                    ToastKind::Warning,
                );
                return false;
            }
        };
        self.write_paste_to_session(
            id,
            &text,
            PastePolicy::clipboard(UnbracketedMultiline::SendVerbatim),
            false,
        )
        .written()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal_attachment::TerminalViewAttachment;
    use iced::futures::{executor::block_on, StreamExt};
    use iced_winit::runtime::{task, Action};

    #[test]
    fn only_a_pure_image_offer_can_trigger_a_codex_key() {
        assert!(image_only("TARGETS\nimage/png\n"));
        assert!(image_only("image/jpeg\nimage/png"));
        assert!(image_only(
            "image/png\napplication/ico\ntext/ico\naudio/x-riff"
        ));
        for offer in [
            "",
            "text/ico\naudio/x-riff",
            "image/png\ntext/ico\ntext/plain",
            "TARGETS",
            "text/plain",
            "image/png\nUTF8_STRING",
            "image/png\ntext/uri-list",
            "image/gif\ntext/plain",
        ] {
            assert!(!image_only(offer));
        }
    }

    #[test]
    fn failed_paste_preserves_only_prior_kitty_releases_in_the_same_generation() {
        use crate::keyboard_reports::Press;
        use iced_winit::futures::event::KeyboardMetadata;

        let mut terminal = crate::terminal::TerminalState::new(80, 24);
        terminal.process_input(b"\x1b[=11u");
        let modifiers = iced::keyboard::Modifiers::empty();
        let metadata = KeyboardMetadata {
            modifiers,
            caps_lock: None,
            num_lock: None,
            composed: false,
            keypad_press: false,
        };
        let mut reports = Reports::default();
        let press = |reports: &mut Reports, named, code| {
            let key = Key::Named(named);
            let event = Press {
                key: &key,
                modified_key: &key,
                physical: Physical::Code(code),
                location: iced::keyboard::Location::Standard,
                modifiers,
                text: None,
                repeat: false,
            };
            let prepared = reports.prepare(&terminal, event, Some(metadata)).unwrap();
            reports.admit(prepared, true);
        };
        press(&mut reports, Named::Control, Code::ControlLeft);
        press(&mut reports, Named::Enter, Code::Enter);
        let view = TerminalViewAttachment::new(1).ticket();
        let mut queue = Queue::default();
        drop(queue.start(view, Task::none(), &reports));
        press(&mut reports, Named::F13, Code::F13);
        press(&mut reports, Named::F14, Code::F14);
        let mut release = |named, code| {
            let physical = Physical::Code(code);
            let bytes = reports.release(&terminal, physical, metadata).unwrap();
            queue.record_release(&Key::Named(named), physical, &bytes);
            bytes
        };
        let control = release(Named::Control, Code::ControlLeft);
        release(Named::Enter, Code::Enter);
        release(Named::F13, Code::F13);
        let read = &queue.reads[0];
        assert_eq!(read.releases, control);
        let generation = terminal.keyboard_report_state().1;
        assert!(reports.rollback_paste(&read.before, generation));
        assert!(reports
            .release(&terminal, Physical::Code(Code::F14), metadata)
            .is_none());
        terminal.process_input(b"\x1b[=0u\x1b[=11u");
        assert!(!reports.rollback_paste(&read.before, terminal.keyboard_report_state().1));
    }

    #[test]
    fn cancelled_read_cannot_complete_a_later_request_on_the_same_view() {
        let view = TerminalViewAttachment::new(1).ticket();
        let mut queue = Queue::default();
        let old = queue.start(
            view.clone(),
            Task::done(Some(Payload::Text("old".into()))),
            &Reports::default(),
        );
        let stale = queue.reads[0].token.clone();
        assert!(queue.defer(b"\r"));
        queue.cancel();
        assert!(block_on(task::into_stream(old).unwrap().next()).is_none());

        // A dropped sender has no output but must still finish this request.
        let next = queue.start(view, Task::none(), &Reports::default());
        let mut actions = task::into_stream(next).unwrap();
        let Some(Action::Output(Message::Pasted(_, request, None))) = block_on(actions.next())
        else {
            panic!("dropped backend must resolve as an unavailable clipboard");
        };
        assert!(!queue.complete(&stale, Some(Payload::Text("late".into()))));
        assert!(queue.pop_ready().is_none());
        assert!(queue.complete(&request, None));
        assert!(!queue.complete(&request, Some(Payload::Text("duplicate".into()))));
        assert!(queue.pop_ready().unwrap().following.is_empty());
        assert!(queue.is_empty());
    }

    #[test]
    fn pending_budget_blocks_overtaking_and_resets_on_cancel() {
        let view = TerminalViewAttachment::new(1).ticket();
        let mut queue = Queue::default();
        for _ in 0..MAX_READS {
            drop(queue.start(view.clone(), Task::none(), &Reports::default()));
        }
        assert!(
            task::into_stream(queue.start(view.clone(), Task::none(), &Reports::default()))
                .is_none()
        );
        assert_eq!(queue.reads.len(), MAX_READS);
        assert!(!queue.defer(b"\r"));
        queue.cancel();
        drop(queue.start(view, Task::none(), &Reports::default()));
        assert!(queue.defer(b"x"));
        queue.defer_docked_submit();
        let token = queue.reads[0].token.clone();
        assert!(queue.complete(&token, Some(Payload::Text("中".into()))));
        assert_eq!(queue.bytes, "中x".len());
        assert!(queue.pop_ready().unwrap().docked_submit);
        assert_eq!(queue.bytes, 0);
    }
}
