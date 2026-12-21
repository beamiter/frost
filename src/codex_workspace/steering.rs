//! An explicit follow-up to the active turn shares the composer with the next draft.
use super::{Action, Message, Panel, Snapshot};
use iced::widget::{button, container, text, tooltip, Id};
use iced::Element;
use std::sync::Arc;

const MAX_BYTES: usize = 64 * 1024;

#[derive(Clone, PartialEq)]
pub(crate) struct Request {
    owner: Id,
    turn: Id,
    edits: u64,
    token: u64,
    text: Arc<str>,
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Steer")
            .field("bytes", &self.text.len())
            .finish_non_exhaustive()
    }
}

pub(super) enum State {
    Idle,
    Waiting(Request),
    // Block another click and ignore a late receipt after a local Stop.
    Stopping,
}

impl Panel {
    fn text_only(&self) -> bool {
        self.draft.active.images.is_empty()
            && self.image_path.is_none()
            && self.reading_image.as_ref() != Some(&self.owner)
            && !self.paste_fallback
    }

    fn steer_request(&self) -> Result<Request, &'static str> {
        match self.steering {
            State::Waiting(_) => return Err("正在等待本轮补充的确认，可继续编辑草稿"),
            State::Stopping => return Err("正在停止当前回合"),
            State::Idle => {}
        }
        if self.switching
            || self.pending.is_some()
            || self.history
            || self.files.is_some()
            || self.navigation.directory
            || self.confirm_full.is_some()
            || self.close_confirmation.is_some()
            || !self.state.ready
            || !self.state.running
            || self.state.thread_id.is_none()
            || self.state.approval.is_some()
            || self.state.approvals_pending > 0
        {
            return Err("当前暂时无法补充指令");
        }
        let token = self
            .state
            .steer_token
            .filter(|&t| t > 0 && Some(t) != self.state.steer_accepted)
            .ok_or("等待当前回合允许补充指令")?;
        if !self.text_only() {
            return Err("仅支持纯文本，图片可在本轮结束后发送");
        }
        let text = self.draft.active.input.text();
        if text.trim().is_empty() {
            return Err("输入要补充给当前回合的指令");
        }
        if text.len() > MAX_BYTES {
            return Err("本轮补充最多 64 KiB（UTF-8）");
        }
        Ok(Request {
            owner: self.owner.clone(),
            turn: self.turn.clone(),
            edits: self.draft.active.edits,
            token,
            text: text.into(),
        })
    }

    pub(super) fn steer_button(&self) -> Element<'static, Message> {
        let request = self.steer_request();
        let hint = request
            .as_ref()
            .err()
            .copied()
            .unwrap_or("立即将编辑器内的文字补充给当前回合");
        let label = if matches!(self.steering, State::Waiting(_)) {
            "补充中…"
        } else {
            "补充本轮"
        };
        let key = request.ok();
        let button = button(text(label).size(13))
            .padding([5, 10])
            .on_press_maybe(key.clone().map(|r| Message::Codex(Action::Steer(r))));
        // A press must never transfer to a new token or a different draft on release.
        crate::widget_identity_scope::scope_key(
            key,
            tooltip(button, text(hint).size(12), tooltip::Position::Top)
                .style(container::rounded_box),
        )
    }

    pub(super) fn steer(&mut self, request: Request) {
        self.refresh();
        if self.steer_request().as_ref() != Ok(&request) {
            return;
        }
        let Some(client) = &self.client else { return };
        match client.steer(request.token, &request.text) {
            Ok(()) => {
                self.steering = State::Waiting(request);
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
    }

    pub(super) fn reconcile_steer(&mut self, next: &Snapshot, changed_thread: bool) {
        if changed_thread {
            self.steering = State::Idle;
            return;
        }
        if let State::Waiting(sent) = &self.steering {
            if next.steer_accepted == Some(sent.token) {
                if !self.switching
                    && sent.owner == self.owner
                    && sent.turn == self.turn
                    && sent.edits == self.draft.active.edits
                    && self.text_only()
                    && self.draft.active.input.text() == sent.text.as_ref()
                {
                    self.draft.active = Default::default();
                }
                self.steering = State::Idle;
            } else if next.steer_token.is_some_and(|t| t != sent.token) {
                // Rejection, timeout or invalidation. An absent token alone
                // can also mean the request or an approval is still pending.
                self.steering = State::Idle;
            }
        }
        if !next.running {
            self.steering = State::Idle;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex_workspace::tests::{sized_draft, snapshot};
    use iced::widget::text_editor;
    use jterm_core::codex_ide::{Attachment, PastedImage};

    fn running() -> Snapshot {
        let mut s = snapshot("/project", Some("one"));
        s.running = true;
        s.steer_token = Some(11);
        s
    }

    fn composing(text: &str) -> Panel {
        let mut p = Panel::new("/project".into());
        p.apply_snapshot(Arc::new(running()));
        p.draft.active.input = text_editor::Content::with_text(text);
        p
    }

    fn attach(p: &mut Panel) {
        let image = PastedImage::from_data_url("data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap();
        p.draft.active.images.push(Attachment::Pasted(image));
    }

    #[test]
    fn only_explicit_text_under_the_utf8_limit_can_steer_a_ready_turn() {
        assert!(composing("  \n\t").steer_request().is_err());
        let limit = sized_draft(MAX_BYTES - 3) + "文";
        assert_eq!(&*composing(&limit).steer_request().unwrap().text, limit);
        assert!(composing(&(limit + "!")).steer_request().is_err());
        let mut p = composing("改为只读");
        assert!(!p.can_submit_shortcut());
        for change in [
            |s: &mut Snapshot| s.steer_token = None,
            |s: &mut Snapshot| s.steer_token = Some(0),
            |s: &mut Snapshot| s.steer_accepted = s.steer_token,
            |s: &mut Snapshot| s.approvals_pending = 1,
            |s: &mut Snapshot| s.ready = false,
            |s: &mut Snapshot| s.running = false,
            |s: &mut Snapshot| s.thread_id = None,
        ] {
            let mut state = running();
            change(&mut state);
            p.state = Arc::new(state);
            assert!(p.steer_request().is_err());
        }
        p.state = Arc::new(running());
        p.reading_image = Some(p.owner.clone());
        assert!(p.steer_request().is_err());
        p.reading_image = None;
        p.image_path = Some("x.png".into());
        assert!(p.steer_request().is_err());
        p.image_path = None;
        assert!(p.steer_request().is_ok());
        attach(&mut p);
        assert!(p.steer_request().is_err());
    }

    #[test]
    fn closing_with_an_unconfirmed_follow_up_still_requires_confirmation_after_an_edit() {
        let mut p = composing("pending");
        p.steering = State::Waiting(p.steer_request().unwrap());
        p.edit_draft(text_editor::Action::SelectAll);
        p.edit_draft(text_editor::Action::Edit(text_editor::Edit::Delete));
        assert!(p.draft.composer_empty());
        assert!(!p.request_close());
        assert!(p.close_confirmation.is_some());
    }

    #[test]
    fn waiting_blocks_duplicates_until_a_matching_receipt_or_token_rotation() {
        let mut p = composing("补充\n  内容");
        let mut s = running();
        p.steering = State::Waiting(p.steer_request().unwrap());
        for approval_count in [0, 1, 0] {
            s.approvals_pending = approval_count;
            s.steer_accepted = Some(10);
            p.apply_snapshot(Arc::new(s.clone()));
            assert!(matches!(p.steering, State::Waiting(_)));
            assert!(p.steer_request().is_err());
            assert_eq!(p.draft.active.input.text(), "补充\n  内容");
            s.steer_token = None;
        }
        s.steer_token = Some(12);
        s.error = Some("rejected".into());
        p.apply_snapshot(Arc::new(s.clone()));
        let retry = p.steer_request().unwrap();
        assert_eq!(retry.token, 12);
        assert_eq!(&*retry.text, "补充\n  内容");
        p.steering = State::Waiting(retry);
        s.error = None;
        s.steer_token = None;
        s.steer_accepted = Some(12);
        s.running = false; // The UI may first observe the receipt after completion.
        p.apply_snapshot(Arc::new(s.clone()));
        assert!(p.draft.composer_empty());
        p.draft.active.input = text_editor::Content::with_text("补充\n  内容");
        p.apply_snapshot(Arc::new(s));
        assert_eq!(p.draft.active.input.text(), "补充\n  内容");
    }

    #[test]
    fn editing_and_restoring_identical_text_keeps_the_new_draft() {
        use text_editor::{
            Action::Edit,
            Edit::{Backspace, Insert},
        };
        let mut p = composing("abc");
        let sent = p.steer_request().unwrap();
        p.steering = State::Waiting(sent.clone());
        p.edit_draft(Edit(Insert('d')));
        p.edit_draft(Edit(Backspace));
        assert_eq!(p.draft.active.input.text(), "abc");
        let mut s = running();
        s.steer_token = Some(12);
        s.steer_accepted = Some(sent.token);
        p.apply_snapshot(Arc::new(s));
        assert_eq!(p.draft.active.input.text(), "abc");
        assert_ne!(p.steer_request().unwrap().edits, sent.edits);
    }

    #[test]
    fn late_receipts_preserve_edits_attachments_and_interrupted_or_parked_drafts() {
        for change in [
            |p: &mut Panel| p.draft.active.input = text_editor::Content::with_text("next"),
            attach,
            |p: &mut Panel| p.owner = Id::unique(),
            |p: &mut Panel| p.turn = Id::unique(),
            |p: &mut Panel| p.reading_image = Some(p.owner.clone()),
            |p: &mut Panel| p.steering = State::Stopping,
            |p: &mut Panel| p.apply_snapshot(Arc::new(snapshot("/project", Some("one")))),
        ] {
            let mut p = composing("original");
            p.steering = State::Waiting(p.steer_request().unwrap());
            change(&mut p);
            let expected = p.draft.active.input.text();
            let images = p.draft.active.images.len();
            let mut s = running();
            s.steer_token = Some(12);
            s.steer_accepted = Some(11);
            p.apply_snapshot(Arc::new(s));
            assert_eq!(p.draft.active.input.text(), expected);
            assert_eq!(p.draft.active.images.len(), images);
            assert!(!matches!(p.steering, State::Waiting(_)));
        }

        let mut p = composing("original");
        p.steering = State::Waiting(p.steer_request().unwrap());
        let mut other = snapshot("/project", Some("two"));
        other.steer_accepted = Some(11);
        p.apply_snapshot(Arc::new(other));
        assert!(matches!(p.steering, State::Idle));
        p.apply_snapshot(Arc::new(snapshot("/project", Some("one"))));
        assert_eq!(p.draft.active.input.text(), "original");
    }

    #[test]
    fn mouse_release_must_match_the_pressed_token_and_text() {
        use iced::advanced::{layout, widget::Tree, Layout, Shell};
        use iced::{mouse, Event, Point, Rectangle, Size};

        let renderer = iced::Renderer::Secondary(crate::test_renderer::software_renderer());
        let mouse = |tree: &mut Tree, p: &Panel, event| {
            let mut view = p.steer_button();
            tree.diff(view.as_widget());
            let bounds = Rectangle::with_size(Size::new(180., 42.));
            let node = view.as_widget_mut().layout(
                tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, bounds.size()),
            );
            let mut messages = Vec::new();
            view.as_widget_mut().update(
                tree,
                &Event::Mouse(event),
                Layout::new(&node),
                mouse::Cursor::Available(Point::new(10., 10.)),
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut Shell::new(&mut messages),
                &bounds,
            );
            messages
        };
        let mut p = composing("old");
        let mut tree = Tree::new(p.steer_button().as_widget());
        let down = mouse::Event::ButtonPressed(mouse::Button::Left);
        let up = mouse::Event::ButtonReleased(mouse::Button::Left);
        assert!(mouse(&mut tree, &p, down).is_empty());
        p.draft.active.input = text_editor::Content::with_text("new");
        assert!(mouse(&mut tree, &p, up).is_empty());
        assert!(mouse(&mut tree, &p, down).is_empty());
        Arc::make_mut(&mut p.state).steer_token = Some(12);
        assert!(mouse(&mut tree, &p, up).is_empty());
        assert!(mouse(&mut tree, &p, down).is_empty());
        Arc::make_mut(&mut p.state).revision += 1;
        assert!(matches!(
            &mouse(&mut tree, &p, up)[..],
            [Message::Codex(Action::Steer(request))] if request.token == 12 && &*request.text == "new"
        ));
    }
}
