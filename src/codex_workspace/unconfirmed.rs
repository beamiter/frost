//! Keep unconfirmed input separate from assistant replies and confirmed questions.
use super::{Action, Entry, Message};
use iced::widget::{button, column, row, text, Id};
use iced::{Alignment, Element, Length};

pub(super) fn view<'a>(entry: &'a Entry, scope: &Id) -> Element<'a, Message> {
    let blank = entry.text.trim().is_empty();
    let copy = button(text("复制原文").size(13))
        .style(button::text)
        .padding([6, 10]);
    let copy = if blank {
        copy
    } else {
        copy.on_press_with(move || Message::Codex(Action::Copy(entry.text.clone())))
    };
    let title = row![
        text("发送未确认")
            .size(14)
            .style(text::danger)
            .width(Length::Fill),
        crate::widget_identity_scope::scope_key((scope.clone(), entry.id, blank), copy),
    ]
    .align_y(Alignment::Center);
    let mut status = column![
        title,
        text(&entry.details)
            .size(13)
            .wrapping(text::Wrapping::WordOrGlyph),
    ]
    .spacing(5);
    if !blank {
        status = status.push(
            text(&entry.text)
                .size(15)
                .wrapping(text::Wrapping::WordOrGlyph),
        );
    }
    status.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex_workspace::{
        tests::{entry, snapshot},
        FindScope, Panel,
    };
    use iced::advanced::{layout, widget::Tree, Layout, Shell};
    use iced::widget::text_editor;
    use iced::{mouse, Event, Point, Rectangle, Size};
    use std::sync::Arc;

    fn status(raw: &str) -> Entry {
        let mut e = entry(51, "status", raw);
        e.status = "unconfirmed".into();
        e.item_type = "unconfirmedInput".into();
        e.details = "请先核对会话再决定是否重发。复制原文不包含附件。".into();
        e.paths = vec!["private.png".into()];
        e
    }

    #[test]
    fn copying_unconfirmed_input_preserves_exact_plain_text_and_excludes_metadata() {
        let renderer = iced::Renderer::Secondary(crate::test_renderer::software_renderer());
        let scope = Id::unique();
        let raw = "  中文\n**原文** ![image](https://invalid.example/x)\n```\n  ";
        let e = status(raw);
        let mut tree = Tree::new(view(&e, &scope).as_widget());
        let mouse = |tree: &mut Tree, entry: &Entry, event| {
            let mut view = view(entry, &scope);
            tree.diff(view.as_widget());
            let bounds = Rectangle::with_size(Size::new(360., 240.));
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
                mouse::Cursor::Available(Point::new(335., 12.)),
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut Shell::new(&mut messages),
                &bounds,
            );
            messages
        };
        let down = mouse::Event::ButtonPressed(mouse::Button::Left);
        let up = mouse::Event::ButtonReleased(mouse::Button::Left);
        assert!(mouse(&mut tree, &e, down).is_empty());
        assert!(matches!(&mouse(&mut tree, &e, up)[..],
            [Message::Codex(Action::Copy(value))] if value == raw));
        assert!(mouse(&mut tree, &e, down).is_empty());
        let mut other = status("other");
        other.id += 1;
        assert!(mouse(&mut tree, &other, up).is_empty());
        for blank in ["", "  \n\t"] {
            let image_only = status(blank);
            assert!(mouse(&mut tree, &image_only, down).is_empty());
            assert!(mouse(&mut tree, &image_only, up).is_empty());
        }
    }

    #[test]
    fn local_status_never_confirms_a_send_or_replaces_newer_text() {
        let mut p = Panel::new("/project".into());
        let mut s = snapshot("/project", Some("one"));
        p.apply_snapshot(Arc::new(s.clone()));
        p.draft.active.input = text_editor::Content::with_text("original");
        p.mark_queued();
        p.draft.active.input = text_editor::Content::with_text("newer");
        let e = status("original");
        assert!(FindScope::All.includes(&e));
        assert!(!FindScope::Replies.includes(&e) && !FindScope::Questions.includes(&e));
        assert!(p.draft_action(&e).is_none());
        s.entries.push(e);
        s.error = Some("send failed".into());
        p.apply_snapshot(Arc::new(s));
        assert!(p.pending.is_none());
        assert_eq!(p.draft.active.input.text(), "newer");
        assert_eq!(p.draft.saved.len(), 1);
        assert!(p.draft.saved[0].unconfirmed);
        assert_eq!(p.draft.saved[0].input.text(), "original");
    }
}
