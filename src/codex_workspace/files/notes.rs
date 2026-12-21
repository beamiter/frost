//! Local annotations refer to the latest structured change, never a path
//! mention. A revision makes the text recoverable but ineligible for export.
use super::{
    control, Action, Change, Element, Id, Index, Message, Panel, Pick, Reviews, Scope, Task,
};
use iced::widget::{
    button, column, container, opaque, operation, row, scrollable, stack, text, text_editor,
};
use iced::{Alignment, Length};

pub(super) const MAX_NOTES: usize = 32;
const MAX_CHARS: usize = 2_000;
const FOLLOW_UP: &str =
    "请逐项核对以下文件批注，结合最新变更解释原因并建议解决方案。先不要修改文件。";

pub(in crate::codex_workspace) fn button_label(picks: usize, notes: usize) -> String {
    let mut label = String::from("会话文件");
    if picks > 0 {
        label.push_str(&format!(" · 已选 {picks}"));
    }
    if notes > 0 {
        label.push_str(&format!(" · 批注 {notes}"));
    }
    label
}

pub(in crate::codex_workspace) struct Note {
    pub(super) path: String,
    pub(super) change: Option<Change>,
    body: String,
}

impl Note {
    pub(super) fn matches(&self, query: &str) -> bool {
        query.is_empty()
            || self.path.to_lowercase().contains(query)
            || self.body.to_lowercase().contains(query)
    }

    pub(super) fn is_current(&self) -> bool {
        self.change.is_some()
    }

    pub(super) fn preview(&self) -> Element<'_, Message> {
        let prefix = if self.is_current() {
            "批注"
        } else {
            "待核对 · 不参与汇总"
        };
        let excerpt = super::super::single_line_preview(&self.body);
        text(format!("{prefix} · {excerpt}"))
            .size(13)
            .wrapping(text::Wrapping::WordOrGlyph)
            .into()
    }
}

pub(super) fn body(notes: &[Note]) -> Option<String> {
    let mut result = String::new();
    for note in notes.iter().filter(|n| n.is_current()) {
        if result.is_empty() {
            result.push_str(FOLLOW_UP);
        }
        result.push_str("\n\n- ");
        result.push_str(&note.path);
        for line in note.body.lines() {
            result.push_str("\n  ");
            result.push_str(line);
        }
    }
    (!result.is_empty()).then_some(result)
}

#[derive(Debug, Clone)]
pub(crate) enum NoteAction {
    Edit(text_editor::Action),
    Save(Id),
    Clear,
    Copy,
    Cancel,
}

pub(super) struct Editor {
    id: Id,
    save: Id,
    path: String,
    change: Option<Change>,
    recheck: bool,
    input: text_editor::Content,
    overflow: bool,
}

impl Editor {
    fn update(&mut self, edit: text_editor::Action) {
        if !edit.is_edit() {
            self.input.perform(edit);
            return;
        }
        // A huge paste should never be shaped by the text editor. Preserve
        // the original text, selection and cursor if an edit exceeds budget.
        if matches!(&edit, text_editor::Action::Edit(text_editor::Edit::Paste(s)) if s.chars().take(MAX_CHARS + 1).count() > MAX_CHARS)
        {
            self.overflow = true;
            return;
        }
        let before = self.input.text();
        let cursor = self.input.cursor();
        self.input.perform(edit);
        self.overflow = self.input.text().chars().count() > MAX_CHARS;
        if self.overflow {
            self.input = text_editor::Content::with_text(&before);
            self.input.move_to(cursor);
        }
    }

    fn view(&self, existing: bool) -> Element<'_, Message> {
        let action = |event| Action::FileNote(self.id.clone(), event);
        let body = self.input.text();
        let status = if self.overflow {
            "超出 2000 字，未应用刚才的输入。".to_owned()
        } else {
            format!("{}/{MAX_CHARS}", body.chars().count())
        };
        let advice = if self.change.is_none() {
            "变更已移出列表。可复制批注或清除，不参与汇总。"
        } else if self.recheck {
            "变更已更新。请重新核对，按新版保存后方可汇总。"
        } else {
            "仅保存在本次会话中，切换项目或对话会清除。"
        };
        let save = action(NoteAction::Save(self.save.clone()));
        let commands = row![
            button(
                text(if self.recheck {
                    "按新版保存"
                } else {
                    "保存批注"
                })
                .size(13)
            )
            .padding([6, 9])
            .on_press_maybe(
                (self.change.is_some() && !body.trim().is_empty()).then_some(Message::Codex(save))
            ),
            control("取消  Esc", action(NoteAction::Cancel)),
            control("复制批注", action(NoteAction::Copy)),
            existing.then(|| control("清除批注", action(NoteAction::Clear)).style(button::danger)),
            text(status).size(12),
        ]
        .spacing(6)
        .align_y(Alignment::Center)
        .wrap();
        let input = text_editor(&self.input)
            .id(self.id.clone())
            .size(14)
            .height(Length::Fixed(92.))
            .placeholder("记录问题或建议，可用 Enter 换行…")
            .on_action(move |a| {
                Message::Codex(Action::FileNote(self.id.clone(), NoteAction::Edit(a)))
            });
        let form = column![
            text(format!("文件批注 · {}", self.path))
                .size(14)
                .wrapping(text::Wrapping::WordOrGlyph),
            input,
            text(advice).size(12),
            crate::widget_identity_scope::scope_key(self.save.clone(), commands)
        ]
        .spacing(8)
        .padding(12);
        crate::widget_identity_scope::scope_key(
            self.id.clone(),
            opaque(
                container(scrollable(form))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(container::rounded_box),
            ),
        )
    }
}

// An inline code delimiter must be longer than every run of backticks in
// the filename. Pad both edges when a delimiter would touch a backtick.
fn inline_path(path: &str) -> String {
    let longest = path.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    let pad = if path.starts_with('`') || path.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{path}{pad}{fence}")
}

// A blank line and six spaces create an indented code block inside the
// list item. Even fenced code, raw HTML and image links remain literal.
fn append_literal(result: &mut String, note: &str) {
    let normalized = note
        .replace("\r\n", "\n")
        .replace(['\r', '\u{85}', '\u{2028}', '\u{2029}'], "\n");
    let safe = jterm_core::review_input::safe_multiline_display(&normalized, usize::MAX);
    result.push('\n');
    for line in safe.lines() {
        if !line.is_empty() {
            result.push_str("      ");
            result.push_str(line);
        }
        result.push('\n');
    }
    result.push('\n');
}

impl Index {
    /// Export only reviewed state, relative paths and still-current annotations.
    /// Traverse the full index, never the visible subset or a picked mention.
    pub(super) fn checklist(&self, reviews: &Reviews, notes: &[Note]) -> Option<String> {
        let mut result = String::new();
        let mut total = 0;
        let mut reviewed = 0;
        let mut skipped = notes.len();
        for item in self.items.iter().filter(|item| item.change.is_some()) {
            total += 1;
            if item.reviewed(reviews) {
                reviewed += 1;
                result.push_str("- [x] ");
            } else {
                result.push_str("- [ ] ");
            }
            result.push_str(&inline_path(&item.path));
            result.push('\n');
            if let Some(note) = notes
                .iter()
                .find(|note| note.path == item.path && note.change == item.change)
            {
                skipped -= 1;
                append_literal(&mut result, &note.body);
            }
        }
        if total == 0 {
            return None;
        }
        let mut heading = format!("## 审查清单 · 已阅 {reviewed}/{total}");
        if skipped > 0 {
            heading.push_str(&format!(" · 已跳过 {skipped} 条待核对批注"));
        }
        Some(format!("{heading}\n\n{result}"))
    }

    pub(in crate::codex_workspace) fn editing(&self) -> bool {
        self.editor.is_some()
    }

    pub(in crate::codex_workspace) fn focus(&self) -> Id {
        self.editor.as_ref().map_or(super::FILTER, |e| e.id.clone())
    }

    pub(in crate::codex_workspace) fn escape(&self) -> Action {
        if let Some(editor) = &self.editor {
            Action::FileNote(editor.id.clone(), NoteAction::Cancel)
        } else if self.reviewing() {
            Action::FileBatch(self.batch.clone(), super::Batch::EndReview)
        } else {
            Action::FilesClose(self.session.clone())
        }
    }

    pub(super) fn change_for(&self, path: &str) -> Option<Change> {
        self.items
            .iter()
            .find(|item| item.path == path)
            .and_then(|item| item.change)
    }

    pub(super) fn refresh_notes(&mut self, notes: &mut [Note]) {
        for note in notes {
            if note.change != self.change_for(&note.path) {
                // A later retransmission of an old patch must not restore consent.
                note.change = None;
            }
        }
        if let Some(editor) = &mut self.editor {
            let current = self
                .items
                .iter()
                .find(|r| r.path == editor.path)
                .and_then(|r| r.change);
            if editor.change != current {
                editor.save = Id::unique();
                editor.recheck = true;
                editor.change = current;
            }
        }
    }

    pub(super) fn detached<'a>(&self, notes: &'a [Note]) -> Vec<&'a Note> {
        if self.scope != Scope::Notes {
            return vec![];
        }
        let query = self.query.trim().to_lowercase();
        notes
            .iter()
            .filter(|note| self.change_for(&note.path).is_none() && note.matches(&query))
            .collect()
    }

    pub(super) fn note_button<'a>(
        &self,
        path: &str,
        note: Option<&Note>,
        total: usize,
    ) -> iced::widget::Button<'a, Message> {
        let label = match note {
            None if total >= MAX_NOTES => "已达上限",
            None => "写批注",
            Some(n) if n.is_current() => "改批注",
            Some(_) => "待核对",
        };
        button(text(label).size(13))
            .style(button::secondary)
            .padding([4, 6])
            .on_press_maybe((note.is_some() || total < MAX_NOTES).then(|| {
                Message::Codex(Action::FileBatch(
                    self.batch.clone(),
                    super::Batch::Annotate(path.to_owned()),
                ))
            }))
    }

    pub(super) fn detached_row<'a>(&self, note: &'a Note) -> Element<'a, Message> {
        crate::widget_identity_scope::scope_key(
            (self.batch.clone(), note.path.clone()),
            container(
                column![
                    row![
                        text(format!("{} · 变更已移出", note.path))
                            .width(Length::Fill)
                            .size(14),
                        self.note_button(&note.path, Some(note), MAX_NOTES)
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                    note.preview(),
                ]
                .spacing(4),
            )
            .padding([6, 8])
            .width(Length::Fill)
            .style(container::rounded_box),
        )
    }

    pub(super) fn with_editor<'a>(
        &'a self,
        list: Element<'a, Message>,
        notes: &[Note],
    ) -> Element<'a, Message> {
        // Keep the same stack and scrollable alive under the editor.
        let mut layers = stack![list];
        if let Some(editor) = &self.editor {
            layers = layers.push(editor.view(notes.iter().any(|note| note.path == editor.path)));
        }
        layers.into()
    }

    pub(super) fn edit_note(
        &mut self,
        path: &str,
        notes: &[Note],
        picks: &[Pick],
        reviews: &Reviews,
    ) -> Task<Message> {
        let existing = notes.iter().find(|note| note.path == path);
        let change = self.change_for(path);
        let room = existing.is_some() || notes.len() < MAX_NOTES;
        let available = if self.reviewing() {
            // The review bar can name a path hidden by the original filter.
            // It never authorizes another path, even if that path is visible.
            room && change.is_some() && self.reviewing_path(path)
        } else if change.is_some() {
            room && self
                .visible(picks, reviews, notes)
                .iter()
                .any(|item| item.path == path)
        } else {
            self.detached(notes).iter().any(|note| note.path == path)
        };
        if !available {
            return Task::none();
        }
        let mut input = text_editor::Content::with_text(existing.map_or("", |n| &n.body));
        input.perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
        self.editor = Some(Editor {
            path: path.into(),
            id: Id::unique(),
            save: Id::unique(),
            change,
            recheck: existing.is_some_and(|n| !n.is_current()),
            input,
            overflow: false,
        });
        self.session = Id::unique();
        self.retire_actions();
        operation::focus(self.focus())
    }
}

impl Panel {
    pub(in crate::codex_workspace) fn file_note(
        &mut self,
        token: &Id,
        event: NoteAction,
    ) -> Task<Message> {
        self.refresh();
        if self.switching || self.close_confirmation.is_some() {
            return Task::none();
        }
        let Some(files) = self.files.as_mut() else {
            return Task::none();
        };
        let Some(editor) = files.editor.as_mut().filter(|e| &e.id == token) else {
            return Task::none();
        };
        match event {
            NoteAction::Copy => return iced::clipboard::write(editor.input.text()),
            NoteAction::Edit(action) => {
                if editor.change.is_some() || !action.is_edit() {
                    editor.update(action);
                }
                return Task::none();
            }
            NoteAction::Save(save) => {
                let Some(change) = editor.change.filter(|_| editor.save == save) else {
                    return Task::none();
                };
                let body = editor.input.text();
                if body.trim().is_empty() || body.chars().count() > MAX_CHARS {
                    return Task::none();
                }
                let note = Note {
                    path: editor.path.clone(),
                    body,
                    change: Some(change),
                };
                if let Some(old) = self.file_notes.iter_mut().find(|n| n.path == editor.path) {
                    *old = note;
                } else if self.file_notes.len() < MAX_NOTES {
                    self.file_notes.push(note);
                } else {
                    return Task::none();
                }
            }
            NoteAction::Clear => self.file_notes.retain(|n| n.path != editor.path),
            NoteAction::Cancel => {}
        }
        files.editor = None;
        files.session = Id::unique();
        files.retire_actions();
        if files.reviewing() {
            // The review has no filter input. Leave the transcript in place
            // and avoid moving keyboard focus to the message composer.
            Task::none()
        } else {
            operation::focus(super::FILTER)
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::codex_workspace::{
        files::{
            tests::{batch, files_open, fixture, visible_paths},
            Batch, Command, Outcome, Pick,
        },
        tests::{entry, sized_draft, snapshot},
        MAX_PROMPT_BYTES,
    };
    use iced::widget::text_editor::{Action as EditAction, Edit};
    use std::sync::Arc;

    fn editor(p: &Panel) -> &Editor {
        p.files.as_ref().unwrap().editor.as_ref().unwrap()
    }

    fn apply(p: &mut Panel, action: NoteAction) {
        let token = editor(p).id.clone();
        let _ = p.file_note(&token, action);
    }

    fn paste(p: &mut Panel, value: &str) {
        apply(
            p,
            NoteAction::Edit(EditAction::Edit(Edit::Paste(Arc::new(value.into())))),
        );
    }

    fn save(p: &mut Panel) {
        let token = editor(p).save.clone();
        apply(p, NoteAction::Save(token));
    }

    pub(in crate::codex_workspace::files) fn add(p: &mut Panel, path: &str, value: &str) {
        batch(p, Batch::Annotate(path.into()));
        paste(p, value);
        save(p);
    }

    #[test]
    fn unread_navigation_keeps_note_filters_and_annotations_intact() {
        let mut p = files_open(&fixture());
        add(&mut p, "src/lib.rs", "审查说明");
        batch(&mut p, Batch::Show(Scope::Notes));
        p.files.as_mut().unwrap().set_query("审查".into());
        let before = body(&p.file_notes);
        batch(&mut p, Batch::NextUnread);
        assert!(p.files.as_ref().unwrap().reviewing());
        batch(&mut p, Batch::EndReview);
        assert_eq!(body(&p.file_notes), before);
        assert_eq!(visible_paths(&p), ["src/lib.rs"]);
    }

    fn append(p: &mut Panel) {
        let owner = p.owner.clone();
        batch(p, Batch::AppendNotes(owner));
    }

    #[test]
    fn checklist_uses_all_changes_and_ignores_picks_filters_and_transcript_text() {
        let mut state = fixture();
        state.entries[1].details = "internal command and raw diff".into();
        let mut p = files_open(&state);
        p.draft.active.input = text_editor::Content::with_text("not for handoff");
        let owner = p.owner.clone();
        add(&mut p, "src/lib.rs", "请核查\n第二行");
        for command in [Command::Toggle, Command::ToggleReviewed] {
            let item = p.files.as_ref().unwrap().items[0].token.clone();
            assert!(matches!(p.file_action(&item, command), Outcome::Selected));
        }
        batch(&mut p, Batch::Show(Scope::Pending));
        let files = p.files.as_mut().unwrap();
        let old = files.batch.clone();
        files.set_query("absent".into());
        let current = files.batch.clone();
        assert!(visible_paths(&p).is_empty());
        assert_eq!(p.file_batch(&old, Batch::CopyChecklist).units(), 0);
        assert_eq!(p.file_batch(&current, Batch::CopyChecklist).units(), 1);
        let files = p.files.as_ref().unwrap();
        assert_eq!(files.batch, current);
        assert_eq!(files.query, "absent");
        assert_eq!(p.owner, owner);
        assert_eq!(p.draft.active.input.text(), "not for handoff");
        assert_eq!(Pick::body(&p.file_picks, false), "- src/main.rs:22:3");
        assert_eq!(files.checklist(&p.file_reviews, &p.file_notes).unwrap(),
            "## 审查清单 · 已阅 1/2\n\n- [x] `src/main.rs`\n- [ ] `src/lib.rs`\n\n      请核查\n      第二行\n\n");
    }

    #[test]
    fn note_text_filter_includes_detached_notes_but_never_leaks_them_into_checklists() {
        let mut state = fixture();
        let mut p = files_open(&state);
        add(&mut p, "src/main.rs", "Check PAGE\n请核查");
        add(&mut p, "src/lib.rs", "Check PAGE two");
        p.files.as_mut().unwrap().set_query("page".into());
        assert!(visible_paths(&p).is_empty());
        batch(&mut p, Batch::Show(Scope::Notes));
        p.files.as_mut().unwrap().set_query("核查".into());
        assert_eq!(visible_paths(&p), ["src/main.rs"]);
        p.files.as_mut().unwrap().set_query(" page ".into());
        assert_eq!(visible_paths(&p), ["src/main.rs", "src/lib.rs"]);
        let batch_id = p.files.as_ref().unwrap().batch.clone();
        state.entries[1].paths = vec!["src/main.rs".into()];
        p.apply_snapshot(Arc::new(state.clone()));
        assert_eq!(p.file_batch(&batch_id, Batch::CopyChecklist).units(), 0);
        let files = p.files.as_ref().unwrap();
        assert_eq!(visible_paths(&p), ["src/main.rs"]);
        assert_eq!(files.detached(&p.file_notes).len(), 1);
        assert_eq!(
            files.checklist(&p.file_reviews, &p.file_notes).unwrap(),
            "## 审查清单 · 已阅 0/1 · 已跳过 2 条待核对批注\n\n- [ ] `src/main.rs`\n"
        );
        state.entries.remove(1);
        p.apply_snapshot(Arc::new(state));
        let files = p.files.as_ref().unwrap();
        assert!(files.checklist(&p.file_reviews, &p.file_notes).is_none());
        let token = files.batch.clone();
        assert_eq!(p.file_batch(&token, Batch::CopyChecklist).units(), 0);
    }

    #[test]
    fn filenames_and_notes_cannot_break_out_of_markdown_code() {
        assert_eq!(inline_path("`a``b`"), "``` `a``b` ```");
        assert_eq!(inline_path("![link](image.png)"), "`![link](image.png)`");
        let mut result = String::new();
        append_literal(
            &mut result,
            "```\r\n- [x] disguised\r![img](https://example.invalid)\u{2028}<img src=x>\n\n```",
        );
        assert_eq!(result, "\n      ```\n      - [x] disguised\n      ![img](https://example.invalid)\n      <img src=x>\n\n      ```\n\n");
    }

    #[test]
    fn notes_follow_changes_and_export_all_active_paths_independently_of_filters_and_picks() {
        let mut p = files_open(&fixture());
        p.draft.active.input = text_editor::Content::with_text("保留原有草稿 ");
        let before = p.owner.clone();
        let item = p.files.as_ref().unwrap().items[0].token.clone();
        assert!(matches!(
            p.file_action(&item, Command::Toggle),
            Outcome::Selected
        ));
        batch(&mut p, Batch::Annotate("docs/说明.md".into()));
        assert!(!p.files.as_ref().unwrap().editing());
        add(&mut p, "src/main.rs", "分页有重复？\n增加回归测试。");
        add(&mut p, "src/lib.rs", "空列表如何处理？");
        batch(&mut p, Batch::Show(Scope::Notes));
        assert_eq!(visible_paths(&p), ["src/main.rs", "src/lib.rs"]);
        p.files.as_mut().unwrap().set_query("MAIN".into());
        assert_eq!(visible_paths(&p), ["src/main.rs"]);
        let stale = p.files.as_ref().unwrap().batch.clone();
        batch(&mut p, Batch::Annotate("src/main.rs".into()));
        assert!(matches!(
            p.escape_action(),
            Action::FileNote(_, NoteAction::Cancel)
        ));
        paste(&mut p, "丢弃此次修改");
        apply(&mut p, NoteAction::Cancel);
        let _ = p.file_batch(&stale, Batch::AppendNotes(before.clone()));
        batch(&mut p, Batch::AppendNotes(Id::unique()));
        assert_eq!(p.owner, before);
        append(&mut p);
        assert!(p.files.is_none() && p.pending.is_none());
        assert_ne!(p.owner, before);
        assert_eq!(p.draft.active.input.text(), format!("保留原有草稿 \n\n{FOLLOW_UP}\n\n- src/main.rs\n  分页有重复？\n  增加回归测试。\n\n- src/lib.rs\n  空列表如何处理？"));
        assert_eq!(Pick::body(&p.file_picks, false), "- src/main.rs:22:3");
        assert_eq!(p.file_notes.len(), 2);
        assert!(p.file_reviews.is_empty());
    }

    #[test]
    fn revisions_require_fresh_confirmation_and_keep_editor_and_orphan_text() {
        let mut s = fixture();
        let mut p = files_open(&s);
        add(&mut p, "src/main.rs", "待核对");
        batch(&mut p, Batch::Annotate("src/main.rs".into()));
        let old = editor(&p).save.clone();
        paste(&mut p, "的问题");
        s.entries[1].details = "changed".into();
        p.apply_snapshot(Arc::new(s.clone()));
        apply(&mut p, NoteAction::Save(old));
        assert!(editor(&p).recheck);
        assert_eq!(editor(&p).input.text(), "待核对的问题");
        assert!(body(&p.file_notes).is_none());
        save(&mut p);
        assert!(body(&p.file_notes).unwrap().ends_with("待核对的问题"));
        p.files = None;
        s.entries.remove(1);
        p.apply_snapshot(Arc::new(s.clone()));
        let _ = p.open_files(&p.navigation.scope.clone());
        batch(&mut p, Batch::Show(Scope::Notes));
        let files = p.files.as_ref().unwrap();
        assert_eq!(files.detached(&p.file_notes).len(), 1);
        append(&mut p);
        assert!(p.draft.is_empty());
        batch(&mut p, Batch::Annotate("src/main.rs".into()));
        paste(&mut p, "不会保存");
        save(&mut p);
        assert_eq!(editor(&p).input.text(), "待核对的问题");
        apply(&mut p, NoteAction::Clear);
        assert!(p.file_notes.is_empty());
    }

    #[test]
    fn unchanged_stream_keeps_notes_while_thread_switches_isolate_them() {
        let mut s = fixture();
        let mut p = files_open(&s);
        add(&mut p, "src/lib.rs", "问题一");
        s.entries[2].text.push_str(" another delta");
        p.apply_snapshot(Arc::new(s.clone()));
        assert!(body(&p.file_notes).is_some());
        assert!(!p.request_close());
        p.close_confirmation = None;
        batch(&mut p, Batch::Annotate("src/main.rs".into()));
        let old = editor(&p).id.clone();
        p.apply_snapshot(Arc::new(snapshot("/project", Some("two"))));
        assert!(p.files.is_none() && p.file_notes.is_empty());
        p.apply_snapshot(Arc::new(s));
        let _ = p.open_files(&p.navigation.scope.clone());
        add(&mut p, "src/lib.rs", "问题二");
        let _ = p.file_note(&old, NoteAction::Clear);
        assert_eq!(p.file_notes.len(), 1);
        p.apply_snapshot(Arc::new(snapshot("/another", Some("one"))));
        assert!(p.file_notes.is_empty());
    }

    #[test]
    fn reviewing_a_hidden_path_keeps_the_filter_mention_pick_and_reading_position() {
        use crate::codex_workspace::Anchor;
        let mut p = files_open(&fixture());
        p.draft.active.input = text_editor::Content::with_text("保留草稿");
        for command in [Command::Select(1), Command::Toggle] {
            let token = p.files.as_ref().unwrap().items[0].token.clone();
            assert!(matches!(p.file_action(&token, command), Outcome::Selected));
        }
        batch(&mut p, Batch::Show(Scope::Changes));
        p.files.as_mut().unwrap().set_query("lib".into());
        assert_eq!(visible_paths(&p), ["src/lib.rs"]);
        batch(&mut p, Batch::NextUnread);
        let location = Some(Anchor { id: 9, inset: 17. });
        let scope = p.navigation.scope.clone();
        p.read(&scope, location);
        batch(&mut p, Batch::Annotate("src/lib.rs".into()));
        assert!(!p.files.as_ref().unwrap().editing());
        batch(&mut p, Batch::Annotate("src/main.rs".into()));
        assert_eq!(p.files.as_ref().unwrap().focus(), editor(&p).id);
        paste(&mut p, "审查\n建议");
        p.read(&scope, None);
        batch(&mut p, Batch::ToggleCurrent);
        batch(&mut p, Batch::NextUnread);
        batch(&mut p, Batch::EndReview);
        save(&mut p);
        assert!(p.files.as_ref().unwrap().reviewing_path("src/main.rs"));
        assert_eq!(p.file_notes[0].body, "审查\n建议");
        batch(&mut p, Batch::Annotate("src/main.rs".into()));
        paste(&mut p, "取消");
        let Action::FileNote(id, NoteAction::Cancel) = p.escape_action() else {
            panic!("The first Escape closes the note editor");
        };
        let _ = p.file_note(&id, NoteAction::Cancel);
        assert!(p.files.as_ref().unwrap().reviewing_path("src/main.rs"));
        assert_eq!(p.file_notes[0].body, "审查\n建议");
        assert_eq!(p.navigation.anchor, location);
        assert!(p.file_reviews.is_empty());
        batch(&mut p, Batch::EndReview);
        let files = p.files.as_ref().unwrap();
        assert_eq!(files.scope, Scope::Changes);
        assert_eq!(files.query, "lib");
        assert_eq!(files.items[0].selected, Some(1));
        assert_eq!(p.file_picks.len(), 1);
        assert_eq!(p.draft.active.input.text(), "保留草稿");
    }

    #[test]
    fn review_note_requires_fresh_confirmation_after_revision_and_cannot_save_after_removal() {
        let mut s = fixture();
        let mut p = files_open(&s);
        batch(&mut p, Batch::NextUnread);
        add(&mut p, "src/main.rs", "before");
        batch(&mut p, Batch::Annotate("src/main.rs".into()));
        paste(&mut p, " edit");
        let id = editor(&p).id.clone();
        let old = editor(&p).save.clone();
        s.entries[1].details = "revised".into();
        p.apply_snapshot(Arc::new(s.clone()));
        apply(&mut p, NoteAction::Save(old));
        assert!(editor(&p).recheck);
        assert_eq!(editor(&p).id, id);
        assert!(body(&p.file_notes).is_none());
        save(&mut p);
        assert_eq!(p.file_notes[0].body, "before edit");
        batch(&mut p, Batch::Annotate("src/main.rs".into()));
        assert!(!p.files.as_ref().unwrap().editing());
        batch(&mut p, Batch::NextUnread);
        batch(&mut p, Batch::Annotate("src/main.rs".into()));
        s.entries.remove(1);
        p.apply_snapshot(Arc::new(s));
        paste(&mut p, "not allowed");
        save(&mut p);
        assert!(editor(&p).change.is_none());
        assert_eq!(editor(&p).input.text(), "before edit");
        apply(&mut p, NoteAction::Clear);
        assert!(p.file_notes.is_empty());
        assert!(p.files.as_ref().unwrap().reviewing());
        assert!(p.file_reviews.is_empty() && p.draft.is_empty());
    }

    #[test]
    fn review_note_editor_takes_enter_and_cannot_submit_a_draft() {
        let mut s = fixture();
        s.steer_token = Some(3);
        let mut p = files_open(&s);
        p.draft.active.input = text_editor::Content::with_text("待发送");
        batch(&mut p, Batch::NextUnread);
        batch(&mut p, Batch::Annotate("src/main.rs".into()));
        assert!(
            matches!(&native_enter(&p, iced::keyboard::Modifiers::empty())[..],
                [Message::Codex(Action::FileNote(id, NoteAction::Edit(EditAction::Edit(Edit::Enter))))] if *id == editor(&p).id
            )
        );
        for event in native_enter(&p, iced::keyboard::Modifiers::CTRL) {
            assert!(matches!(
                event,
                Message::Codex(Action::FileNote(_, NoteAction::Edit(_)))
            ));
        }
        assert!(!p.can_submit_shortcut() && p.pending.is_none());
        assert_eq!(p.draft.active.input.text(), "待发送");
    }

    fn native_enter(p: &Panel, modifiers: iced::keyboard::Modifiers) -> Vec<Message> {
        use iced::advanced::{layout, widget::operation::focusable, widget::Tree, Layout, Shell};
        use iced::{keyboard, mouse, Event, Rectangle, Size};

        let files = p.files.as_ref().unwrap();
        let mut view = if files.reviewing() {
            files.review_view(p, iced::widget::Space::new().height(Length::Fill).into(), 6)
        } else {
            files.view(p, true)
        };
        let mut tree = Tree::new(view.as_widget());
        let renderer = iced::Renderer::Secondary(crate::test_renderer::software_renderer());
        let bounds = Rectangle::with_size(Size::new(325.0, 300.0));
        let node = view.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, bounds.size()),
        );
        let layout = Layout::new(&node);
        view.as_widget_mut().operate(
            &mut tree,
            layout,
            &renderer,
            &mut focusable::focus(files.focus()),
        );
        let mut messages = Vec::new();
        let key = keyboard::Key::Named(keyboard::key::Named::Enter);
        view.as_widget_mut().update(
            &mut tree,
            &Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Enter),
                modifiers,
                location: keyboard::Location::Standard,
                text: None,
                repeat: false,
            }),
            layout,
            mouse::Cursor::Unavailable,
            &renderer,
            &mut iced::advanced::clipboard::Null,
            &mut Shell::new(&mut messages),
            &bounds,
        );
        messages
    }

    #[test]
    fn native_note_editor_receives_enter_without_submitting_even_in_a_narrow_pane() {
        let mut p = files_open(&fixture());
        batch(&mut p, Batch::Annotate("src/main.rs".into()));
        let messages = native_enter(&p, iced::keyboard::Modifiers::empty());
        assert!(matches!(&messages[..],
            [Message::Codex(Action::FileNote(id, NoteAction::Edit(EditAction::Edit(Edit::Enter))))] if *id == editor(&p).id
        ));
        assert!(p.draft.is_empty() && p.pending.is_none());
    }

    #[test]
    fn scalar_and_file_limits_preserve_edits_and_overflow_keeps_the_original_draft() {
        let mut s = fixture();
        for id in 0..=MAX_NOTES {
            let mut change = entry(id as u64 + 100, "activity", "change");
            change.item_type = "fileChange".into();
            change.paths = vec![format!("f{id}.rs")];
            s.entries.push(change);
        }
        let mut p = files_open(&s);
        let maximum = "文".repeat(MAX_CHARS);
        batch(&mut p, Batch::Annotate("f0.rs".into()));
        paste(&mut p, &maximum);
        paste(&mut p, "x");
        assert!(editor(&p).overflow);
        assert_eq!(editor(&p).input.text(), maximum);
        apply(&mut p, NoteAction::Edit(EditAction::SelectAll));
        paste(&mut p, &"x".repeat(MAX_CHARS + 1));
        assert_eq!(editor(&p).input.text(), maximum);
        paste(&mut p, "替代");
        save(&mut p);
        assert_eq!(p.file_notes[0].body, "替代");
        for id in 1..MAX_NOTES {
            add(&mut p, &format!("f{id}.rs"), "评注");
        }
        batch(&mut p, Batch::Annotate(format!("f{MAX_NOTES}.rs")));
        assert!(!p.files.as_ref().unwrap().editing());
        assert_eq!(p.file_notes.len(), MAX_NOTES);
        let draft = sized_draft(MAX_PROMPT_BYTES - 1);
        p.draft.active.input = text_editor::Content::with_text(&draft);
        let owner = p.owner.clone();
        append(&mut p);
        assert_eq!(p.draft.active.input.text(), draft);
        assert!(p.files.is_some() && p.error.is_some());
        assert_eq!(p.owner, owner);
        assert_eq!(p.file_notes.len(), MAX_NOTES);
    }
}
