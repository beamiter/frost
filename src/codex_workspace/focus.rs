//! Focus belongs to an explicit navigation request, never an ordinary stream update.
use super::{Action, Frost, Message, Panel, PROJECT_INPUT};
use iced::widget::{operation, text_editor, text_input, Id};
use iced::{Element, Length, Task};
use std::{cell::Cell, rc::Rc};

pub(super) struct Destination {
    root: String,
    thread: Option<String>,
}

impl Destination {
    pub(super) fn requested(root: &str, action: &Action) -> Option<Self> {
        let thread = match action {
            Action::New => None,
            Action::Resume(thread) => Some(thread.clone()),
            _ => return None,
        };
        Some(Self {
            root: root.into(),
            thread,
        })
    }
}

impl Frost {
    pub(super) fn focus_codex_input(&self, id: Id) -> Task<Message> {
        if !self.focused
            || self.config_panel_open
            || self.palette.is_open
            || self.help_open
            || self.file_preview.owns_keyboard()
            || self.native_enter_ownership.lock().ime_composing()
        {
            return Task::none();
        }
        operation::focus(id)
    }
}

impl Panel {
    pub(super) fn composer_focus(&self) -> Option<Id> {
        (!self.history
            && self.search.is_none()
            && self.files.is_none()
            && !self.navigation.directory
            && self.image_path.is_none()
            && self.close_confirmation.is_none()
            && self.confirm_full.is_none()
            && self.state.approval.is_none()
            && self.state.approvals_pending == 0)
            .then(|| self.owner.clone())
    }

    pub(super) fn take_switch_focus(&mut self) -> Option<Id> {
        let target = self.switch_focus.take()?;
        let owner = self.composer_focus()?;
        if target.root != self.state.root {
            return None;
        }
        if self.switching {
            self.switch_focus = Some(target);
            return None;
        }
        (self.state.error.is_none() && target.thread == self.state.thread_id).then_some(owner)
    }

    pub(super) fn project_input(&self) -> Element<'_, Message> {
        text_input("/path/to/project", &self.root)
            .id(PROJECT_INPUT)
            .on_input(|s| Message::Codex(Action::Root(s)))
            .on_submit(Message::Codex(Action::Connect))
            .size(15)
            .padding(10)
            .into()
    }

    pub(super) fn composer_editor(
        &self,
        composing: bool,
        image_count: usize,
    ) -> Element<'_, Message> {
        // This flag lives only as long as this editor view.
        let queued_edit = Rc::new(Cell::new(false));
        let edited = queued_edit.clone();
        text_editor(&self.draft.active.input)
            .id(self.owner.clone())
            .placeholder(if composing {
                "继续写草稿，当前回合结束后可手动发送…"
            } else if image_count == 0 {
                "描述任务 · Ctrl+V 附图 · Ctrl+Enter 发送"
            } else {
                "可补充说明，点击发送后图片才会交给 Codex"
            })
            .size(15)
            .height(Length::Fixed(84.))
            .on_action(move |a| {
                edited.set(true);
                Message::Codex(Action::Edit(self.owner.clone(), a))
            })
            .key_binding(move |key| self.composer_binding(key, queued_edit.get()))
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex_workspace::{tests::snapshot, ConversationSearch};
    use iced::advanced::{
        input_method::Event as Ime,
        layout,
        widget::{operation::focusable, Tree},
        Layout, Shell,
    };
    use iced::{keyboard, mouse, Event, Rectangle, Size};
    use std::sync::Arc;

    fn type_into(
        tree: &mut Tree,
        mut view: Element<'_, Message>,
        focus: Option<Id>,
    ) -> Vec<Message> {
        let renderer = iced::Renderer::Secondary(crate::test_renderer::software_renderer());
        tree.diff(view.as_widget());
        let bounds = Rectangle::with_size(Size::new(520., 100.));
        let node = view.as_widget_mut().layout(
            tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, bounds.size()),
        );
        let layout = Layout::new(&node);
        if let Some(id) = focus {
            view.as_widget_mut()
                .operate(tree, layout, &renderer, &mut focusable::focus(id));
        }
        let key = keyboard::Key::Character("x".into());
        let mut messages = Vec::new();
        for event in [
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                physical_key: keyboard::key::Physical::Code(keyboard::key::Code::KeyX),
                modifiers: keyboard::Modifiers::empty(),
                location: keyboard::Location::Standard,
                text: Some("x".into()),
                repeat: false,
            }),
            Event::InputMethod(Ime::Opened),
            Event::InputMethod(Ime::Preedit("zhong".into(), None)),
            Event::InputMethod(Ime::Commit("中".into())),
        ] {
            view.as_widget_mut().update(
                tree,
                &event,
                layout,
                mouse::Cursor::Unavailable,
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut Shell::new(&mut messages),
                &bounds,
            );
        }
        messages
    }

    fn composer(p: &Panel) -> Element<'_, Message> {
        crate::widget_identity_scope::scope_key(p.owner.clone(), p.composer_editor(false, 0))
    }

    #[test]
    fn first_input_after_open_connect_project_change_and_reopen_includes_only_committed_ime_text() {
        let mut p = Panel::new("/one".into());
        let mut tree = Tree::new(p.project_input().as_widget());
        for root in ["/one", "/two", "/two"] {
            p.root = root.into();
            let events = type_into(&mut tree, p.project_input(), Some(PROJECT_INPUT));
            assert!(
                matches!(&events[..], [Message::Codex(Action::Root(a)), Message::Codex(Action::Root(b))]
                if a.contains('x') && b.contains('中') && !b.contains("zhong"))
            );
            let mut connecting = snapshot(root, None);
            connecting.ready = false;
            p.apply_snapshot(Arc::new(connecting));
            let focus = p.composer_focus();
            for target in [focus, None] {
                let events = type_into(&mut tree, composer(&p), target);
                assert!(matches!(&events[..], [
                    Message::Codex(Action::Edit(first, text_editor::Action::Edit(text_editor::Edit::Insert('x')))),
                    Message::Codex(Action::Edit(second, text_editor::Action::Edit(text_editor::Edit::Paste(value))))
                ] if *first == p.owner && *second == p.owner && value.as_str() == "中"));
                p.apply_snapshot(Arc::new(snapshot(root, None)));
                assert!(p.take_switch_focus().is_none());
            }
            p.apply_snapshot(Arc::default());
            if root == "/two" {
                p = Panel::new(root.into());
            }
        }
    }

    #[test]
    fn new_and_resume_focus_only_the_requested_destination_once() {
        let mut p = Panel::new("/one".into());
        p.apply_snapshot(Arc::new(snapshot("/one", Some("old"))));
        for (action, target) in [
            (Action::New, None),
            (Action::Resume("next".into()), Some("next")),
        ] {
            let previous = p.owner.clone();
            p.switch_focus = Destination::requested(&p.state.root, &action);
            p.switching = true;
            assert!(p.take_switch_focus().is_none());
            let mut waiting = (*p.state).clone();
            waiting.ready = false;
            p.apply_snapshot(Arc::new(waiting));
            assert!(p.take_switch_focus().is_none());
            p.apply_snapshot(Arc::new(snapshot("/one", target)));
            assert_ne!(p.owner, previous);
            assert_eq!(p.take_switch_focus(), Some(p.owner.clone()));
            assert!(p.take_switch_focus().is_none());
        }
        assert!(Destination::requested("/one", &Action::Archive("next".into())).is_none());
    }

    #[test]
    fn approvals_competing_inputs_and_unrelated_responses_never_take_late_focus() {
        for block in [
            |p: &mut Panel| p.history = true,
            |p: &mut Panel| p.search = Some(ConversationSearch::default()),
            |p: &mut Panel| p.navigation.directory = true,
            |p: &mut Panel| p.image_path = Some(String::new()),
            |p: &mut Panel| p.close_confirmation = Some(Id::unique()),
            |p: &mut Panel| p.confirm_full = Some(1),
            |p: &mut Panel| Arc::make_mut(&mut p.state).approvals_pending = 1,
            |p: &mut Panel| Arc::make_mut(&mut p.state).error = Some("failed".into()),
            |p: &mut Panel| p.apply_snapshot(Arc::new(snapshot("/other", Some("next")))),
            |p: &mut Panel| p.apply_snapshot(Arc::new(snapshot("/one", Some("other")))),
        ] {
            let mut p = Panel::new("/one".into());
            p.apply_snapshot(Arc::new(snapshot("/one", Some("next"))));
            p.switch_focus = Destination::requested("/one", &Action::Resume("next".into()));
            block(&mut p);
            assert!(p.take_switch_focus().is_none());
            assert!(p.switch_focus.is_none());
        }
    }
}
