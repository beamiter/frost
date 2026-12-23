//! Browse the latest indexed change for each unread path without leaving the file index.
use super::{control, Action, Batch, Change, Index, Message, Panel, Reviews, FILTER};
use iced::widget::{column, container, operation, row, scrollable, text, Id};
use iced::{Alignment, Element, Length, Task};

pub(super) struct Current {
    path: String,
    change: Option<Change>,
}

impl Index {
    pub(in crate::codex_workspace) fn reviewing(&self) -> bool {
        self.review.is_some() || self.timeline_target.is_some()
    }

    pub(super) fn refresh_review(&mut self) {
        if let Some(current) = &mut self.review {
            if !self
                .items
                .iter()
                .any(|r| r.path == current.path && r.change == current.change)
            {
                // Do not revive a stale button if a source is removed then reinserted.
                current.change = None;
            }
        }
    }

    fn next_unread(&self, reviews: &Reviews) -> Option<(&str, Change)> {
        // Use the full index, including files hidden by the filter and scope.
        // Revisit a replaced change before advancing to the following path.
        let start = self
            .review
            .as_ref()
            .and_then(|current| {
                let position = self.items.iter().position(|r| r.path == current.path)?;
                Some(position + usize::from(current.change.is_some()))
            })
            .unwrap_or(0);
        self.items
            .iter()
            .cycle()
            .skip(start)
            .take(self.items.len())
            .filter(|r| !r.reviewed(reviews))
            .find_map(|r| Some((r.path.as_str(), r.change?)))
    }

    pub(super) fn next_button(&self, enabled: bool) -> Element<'static, Message> {
        let action = Action::FileBatch(self.batch.clone(), Batch::NextUnread);
        crate::widget_identity_scope::scope_key(
            self.batch.clone(),
            control("下一未阅 · 全索引", action.clone())
                .on_press_maybe(enabled.then_some(Message::Codex(action))),
        )
    }

    pub(super) fn reviewing_path(&self, path: &str) -> bool {
        self.review
            .as_ref()
            .is_some_and(|r| r.path == path && r.change.is_some())
    }

    pub(in crate::codex_workspace) fn review_view<'a>(
        &'a self,
        panel: &'a Panel,
        transcript: Element<'a, Message>,
        gap: u32,
    ) -> Element<'a, Message> {
        let review = column![self.review_bar(panel), transcript]
            .spacing(gap)
            .height(Length::Fill);
        self.with_editor(review.into(), &panel.file_notes)
    }

    fn review_bar(&self, panel: &Panel) -> Option<Element<'static, Message>> {
        if let Some((target, number)) = &self.timeline_target {
            // A historical diff is not necessarily the reviewable version.
            return Some(crate::widget_identity_scope::scope_key(
                self.batch.clone(),
                row![
                    container(scrollable(
                        text(format!(
                            "第 {number} 问 · {}",
                            target.path.as_deref().unwrap_or("提问原文")
                        ))
                        .size(14)
                        .wrapping(text::Wrapping::WordOrGlyph),
                    ))
                    .max_height(46)
                    .width(Length::Fill),
                    control(
                        "返回时间线  Esc",
                        Action::FileBatch(self.batch.clone(), Batch::EndReview)
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            ));
        }
        let current = self.review.as_ref()?;
        let unread = self
            .items
            .iter()
            .filter(|r| r.change.is_some() && !r.reviewed(&panel.file_reviews))
            .count();
        let label = if current.change.is_none() {
            "变更已更新或移除"
        } else if panel.file_reviews.contains_key(&current.path) {
            "撤销已阅"
        } else {
            "标为已阅"
        };
        let action = Action::FileBatch(self.batch.clone(), Batch::ToggleCurrent);
        let actions = row![
            text(format!("未阅 {unread}")).size(13),
            (current.change.is_some()
                && unread > 1
                && !panel.file_reviews.contains_key(&current.path))
            .then(|| control(
                "已阅并下一项",
                Action::FileBatch(self.batch.clone(), Batch::MarkAndAdvance)
            )),
            control(label, action.clone())
                .on_press_maybe(current.change.map(|_| Message::Codex(action))),
            current.change.map(|_| self.note_button(
                &current.path,
                panel.file_notes.iter().find(|n| n.path == current.path),
                panel.file_notes.len(),
            )),
            self.next_button(unread > 0),
            control(
                "返回文件  Esc",
                Action::FileBatch(self.batch.clone(), Batch::EndReview)
            ),
        ]
        .spacing(6)
        .align_y(Alignment::Center)
        .wrap();
        Some(crate::widget_identity_scope::scope_key(
            self.batch.clone(),
            column![
                container(scrollable(
                    text(format!("正在审查 · {}", current.path))
                        .size(14)
                        .wrapping(text::Wrapping::WordOrGlyph),
                ))
                .max_height(46),
                actions
            ]
            .spacing(4),
        ))
    }
}

impl Panel {
    pub(super) fn review_step(&mut self, command: Batch) -> Task<Message> {
        let Some(files) = self.files.as_mut() else {
            return Task::none();
        };
        match command {
            Batch::NextUnread | Batch::MarkAndAdvance => {
                if matches!(command, Batch::MarkAndAdvance) {
                    // file_batch already checked the snapshot and the exact
                    // button token. A retired cursor must never mark a new diff.
                    let Some(Current {
                        path,
                        change: Some(change),
                    }) = &files.review
                    else {
                        return Task::none();
                    };
                    if self.file_reviews.contains_key(path) {
                        return Task::none();
                    }
                    self.file_reviews.insert(path.clone(), *change);
                    files.batch = Id::unique();
                }
                let Some((path, change)) = files.next_unread(&self.file_reviews) else {
                    return Task::none();
                };
                files.review = Some(Current {
                    path: path.to_owned(),
                    change: Some(change),
                });
                files.session = Id::unique();
                files.retire_actions();
                self.reveal_entry(change.entry);
            }
            Batch::ToggleCurrent => {
                let Some(current) = &files.review else {
                    return Task::none();
                };
                let Some(change) = current.change else {
                    return Task::none();
                };
                change.toggle_review(&current.path, &mut self.file_reviews);
                files.batch = Id::unique();
            }
            Batch::EndReview if files.reviewing() => {
                files.review = None;
                files.timeline_target = None;
                files.session = Id::unique();
                files.retire_actions();
                return operation::focus(FILTER);
            }
            _ => {}
        }
        Task::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex_workspace::{
        files::{
            tests::{batch, files_open, fixture, visible_paths},
            Command, Outcome, Pick, Scope,
        },
        tests::snapshot,
    };
    use iced::widget::text_editor;
    use std::sync::Arc;

    fn index(p: &Panel) -> &Index {
        p.files.as_ref().unwrap()
    }

    fn current(p: &Panel) -> &Current {
        index(p).review.as_ref().unwrap()
    }

    #[test]
    fn mark_and_advance_cannot_mark_a_new_version_or_skip_an_unread_sibling() {
        let mut state = fixture();
        let mut p = files_open(&state);
        batch(&mut p, Batch::NextUnread);
        let stale = index(&p).batch.clone();
        state.entries[1].details.push_str("updated");
        p.apply_snapshot(Arc::new(state));
        let _ = p.file_batch(&stale, Batch::MarkAndAdvance);
        batch(&mut p, Batch::MarkAndAdvance);
        assert!(p.file_reviews.is_empty());
        batch(&mut p, Batch::NextUnread);
        let first = index(&p).batch.clone();
        batch(&mut p, Batch::MarkAndAdvance);
        let _ = p.file_batch(&first, Batch::MarkAndAdvance);
        assert_eq!(current(&p).path, "src/lib.rs");
        assert!(p.navigation.selected(9) && p.expanded.contains(&9));
        assert!(p.file_reviews.contains_key("src/main.rs"));
        assert_eq!(p.file_reviews.len(), 1);
        batch(&mut p, Batch::MarkAndAdvance);
        assert_eq!(p.file_reviews.len(), 2);
        assert_eq!(current(&p).path, "src/lib.rs");
        assert!(index(&p).next_unread(&p.file_reviews).is_none());
    }

    #[test]
    fn cycles_unread_paths_including_multiple_paths_in_one_change_and_wraps() {
        let mut p = files_open(&fixture());
        for path in ["src/main.rs", "src/lib.rs", "src/main.rs"] {
            batch(&mut p, Batch::NextUnread);
            assert_eq!(current(&p).path, path);
            assert!(p.navigation.selected(9) && p.expanded.contains(&9));
            assert!(p.file_reviews.is_empty());
        }
        let source = index(&p).batch.clone();
        batch(&mut p, Batch::ToggleCurrent);
        let _ = p.file_batch(&source, Batch::ToggleCurrent);
        assert!(p.file_reviews.contains_key("src/main.rs"));
        batch(&mut p, Batch::NextUnread);
        assert_eq!(current(&p).path, "src/lib.rs");
        batch(&mut p, Batch::ToggleCurrent);
        assert!(index(&p).next_unread(&p.file_reviews).is_none());
        batch(&mut p, Batch::NextUnread);
        assert_eq!(current(&p).path, "src/lib.rs");
        batch(&mut p, Batch::ToggleCurrent);
        assert_eq!(p.file_reviews.len(), 1);
        batch(&mut p, Batch::EndReview);
        assert!(!index(&p).reviewing());
        batch(&mut p, Batch::NextUnread);
        assert_eq!(current(&p).path, "src/lib.rs");
    }

    #[test]
    fn switching_paths_and_locating_a_regular_mention_never_retarget_a_queued_mark() {
        let mut p = files_open(&fixture());
        batch(&mut p, Batch::NextUnread);
        let first = index(&p).batch.clone();
        batch(&mut p, Batch::NextUnread);
        let _ = p.file_batch(&first, Batch::ToggleCurrent);
        assert_eq!(current(&p).path, "src/lib.rs");
        assert!(p.file_reviews.is_empty());
        let second = index(&p).batch.clone();
        batch(&mut p, Batch::EndReview);
        let _ = p.file_batch(&second, Batch::ToggleCurrent);
        let token = index(&p).items[0].token.clone();
        assert!(matches!(
            p.file_action(&token, Command::Locate),
            Outcome::Located
        ));
        assert!(p.files.is_none() && p.navigation.selected(3));
        let _ = p.file_batch(&first, Batch::ToggleCurrent);
        assert!(p.file_reviews.is_empty());
    }

    #[test]
    fn latest_change_wins_over_the_filter_and_frozen_mention_then_esc_restores_both() {
        let mut state = fixture();
        let mut old = state.entries[1].clone();
        old.id = 81;
        old.paths = vec!["src/main.rs:7".into()];
        state.entries.insert(0, old);
        let mut p = files_open(&state);
        p.draft.active.input = text_editor::Content::with_text("保留草稿");
        for command in [Command::Select(1), Command::Select(2), Command::Toggle] {
            let token = index(&p).items[0].token.clone();
            assert!(matches!(p.file_action(&token, command), Outcome::Selected));
        }
        batch(&mut p, Batch::Show(Scope::Picked));
        p.files.as_mut().unwrap().set_query("hidden".into());
        let row_token = index(&p).items[0].token.clone();
        assert!(visible_paths(&p).is_empty());
        batch(&mut p, Batch::NextUnread);
        assert_eq!(current(&p).path, "src/main.rs");
        assert!(p.navigation.selected(9));
        assert!(matches!(
            p.file_action(&row_token, Command::Toggle),
            Outcome::Ignore
        ));
        batch(&mut p, Batch::Clear);
        let Action::FileBatch(id, Batch::EndReview) = p.escape_action() else {
            panic!("Escape must return to the file panel before it can interrupt a turn");
        };
        let _ = p.file_batch(&id, Batch::EndReview);
        assert!(!index(&p).reviewing());
        assert_eq!(index(&p).scope, Scope::Picked);
        assert_eq!(index(&p).query, "hidden");
        assert_eq!(index(&p).items[0].current().entry, 81);
        assert_eq!(Pick::body(&p.file_picks, false), "- src/main.rs:7");
        assert_eq!(p.draft.active.input.text(), "保留草稿");
        assert!(p.file_reviews.is_empty());
    }

    #[test]
    fn long_paths_stay_scrollable_without_pushing_review_controls_off_a_narrow_pane() {
        use iced::advanced::{layout, widget::Tree};
        use iced::Size;

        let renderer = iced::Renderer::Secondary(crate::test_renderer::software_renderer());
        let height = |path: String| {
            let mut state = fixture();
            state.entries[1].paths = vec![path.clone()];
            let mut p = files_open(&state);
            batch(&mut p, Batch::NextUnread);
            assert_eq!(current(&p).path, path);
            let mut view = index(&p).review_bar(&p).unwrap();
            let mut tree = Tree::new(view.as_widget());
            view.as_widget_mut()
                .layout(
                    &mut tree,
                    &renderer,
                    &layout::Limits::new(Size::ZERO, Size::new(320., 600.)),
                )
                .size()
                .height
        };
        let short = height("main.rs".into());
        assert!(short > 0.);
        assert!(height("src/".repeat(420) + "main.rs") <= short + 46.);
    }

    #[test]
    fn edits_eviction_and_switches_never_retarget_the_mark_action() {
        let mut state = fixture();
        let mut p = files_open(&state);
        batch(&mut p, Batch::NextUnread);
        let original = index(&p).batch.clone();
        state.entries[2].text.push('…');
        p.apply_snapshot(Arc::new(state.clone()));
        assert_eq!(index(&p).batch, original);
        state.entries[1].details.push_str("new diff");
        p.apply_snapshot(Arc::new(state.clone()));
        assert!(current(&p).change.is_none());
        let _ = p.file_batch(&original, Batch::ToggleCurrent);
        batch(&mut p, Batch::ToggleCurrent);
        assert!(p.file_reviews.is_empty());
        batch(&mut p, Batch::NextUnread);
        assert_eq!(current(&p).path, "src/main.rs");
        assert!(current(&p).change.is_some());
        batch(&mut p, Batch::ToggleCurrent);
        assert_eq!(p.file_reviews.len(), 1);
        state.entries[1].paths = vec!["src/lib.rs".into()];
        p.apply_snapshot(Arc::new(state));
        assert!(current(&p).change.is_none() && p.file_reviews.is_empty());
        batch(&mut p, Batch::NextUnread);
        assert_eq!(current(&p).path, "src/lib.rs");
        let stale = index(&p).batch.clone();
        p.apply_snapshot(Arc::new(snapshot("/project", Some("other"))));
        let _ = p.file_batch(&stale, Batch::ToggleCurrent);
        assert!(p.files.is_none() && p.file_reviews.is_empty());
    }
}
