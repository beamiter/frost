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
use std::{collections::VecDeque, sync::Arc};

const MAX_READS: usize = 8;

struct Read {
    token: Arc<()>,
    _task: iced::task::Handle,
    // Outer None means still pending. Some(None) is a failed native read.
    result: Option<Option<String>>,
    following: Vec<u8>,
    chat_submit: bool,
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
        read: Task<Option<String>>,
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
            chat_submit: false,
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

    pub(super) fn defer_chat_submit(&mut self) {
        if let Some(read) = self.reads.back_mut() {
            read.chat_submit = true;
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

    fn complete(&mut self, token: &Arc<()>, text: Option<String>) -> bool {
        let Some(read) = self.reads.iter_mut().find(|r| Arc::ptr_eq(&r.token, token)) else {
            return false;
        };
        if read.result.is_some() {
            return false;
        }
        let text = text.filter(|s| s.len() <= MAX_PTY_WRITE_QUEUE_BYTES - self.bytes);
        self.bytes += text.as_ref().map_or(0, String::len);
        read.result = Some(text);
        true
    }

    fn pop_ready(&mut self) -> Option<Read> {
        self.reads.front()?.result.as_ref()?;
        let read = self.reads.pop_front()?;
        self.bytes -= read.following.len() + read.result.as_ref()?.as_ref().map_or(0, String::len);
        Some(read)
    }
}

impl Session {
    pub(super) fn request_paste(
        &mut self,
        read: Task<Option<String>>,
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
        text: Option<String>,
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
        let Some(text) = read.result.take().flatten().filter(|s| !s.is_empty()) else {
            self.push_toast(
                "Paste cancelled: clipboard text unavailable",
                ToastKind::Warning,
            );
            return false;
        };
        let text =
            match crate::review_text::sanitize_prompt_payload(&text, MAX_PTY_WRITE_QUEUE_BYTES) {
                Ok(text) => text,
                Err(error) => {
                    self.push_toast(
                        format!(
                        "Paste rejected: this build has no safe Unicode-risk confirmation ({error})"
                    ),
                        ToastKind::Warning,
                    );
                    return false;
                }
            };
        if !self
            .write_paste_to_session(
                id,
                &text,
                PastePolicy::clipboard(UnbracketedMultiline::SendVerbatim),
                false,
            )
            .written()
        {
            return false;
        }
        let session = &mut self.sessions[self.active];
        if !read.following.is_empty() && !session.write_pty(&read.following) {
            self.push_toast("Input after paste was rejected", ToastKind::Warning);
            return false;
        }
        if read.chat_submit {
            session.terminal.note_chat_submit();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal_attachment::TerminalViewAttachment;
    use iced::futures::{executor::block_on, StreamExt};
    use iced_winit::runtime::{task, Action};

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
            Task::done(Some("old".into())),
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
        assert!(!queue.complete(&stale, Some("late".into())));
        assert!(queue.pop_ready().is_none());
        assert!(queue.complete(&request, None));
        assert!(!queue.complete(&request, Some("duplicate".into())));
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
        queue.defer_chat_submit();
        let token = queue.reads[0].token.clone();
        assert!(queue.complete(&token, Some("中".into())));
        assert_eq!(queue.bytes, "中x".len());
        assert!(queue.pop_ready().unwrap().chat_submit);
        assert_eq!(queue.bytes, 0);
    }
}
