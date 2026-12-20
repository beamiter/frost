//! Project references already supplied by the current Codex conversation.
//! No path probing, directory enumeration or file reads when building this list.
use super::{control, Action, Message, Panel};
use iced::widget::{column, container, operation, row, scrollable, text, text_input, Id};
use iced::{Alignment, Element, Length, Task};
use jterm_core::codex_ide::{Entry, Snapshot};
use std::{collections::HashMap, path::Path};

pub(super) const FILTER: Id = Id::new("codex-file-filter");
pub(super) const LIST: Id = Id::new("codex-file-list");
const LIMIT: usize = 128;

#[derive(Debug, Clone)]
pub(crate) enum Command {
    Preview,
    Locate,
    Insert(Id),
}

pub(super) enum Outcome {
    Ignore,
    Located,
    Preview(String, String),
    FocusDraft,
}

struct Reference {
    token: Id,
    entry: u64,
    raw: String,
    path: String,
    change: bool,
}

pub(super) struct Index {
    pub(super) session: Id,
    pub(super) query: String,
    items: Vec<Reference>,
    limited: bool,
}

fn sources(entries: &[Entry]) -> impl DoubleEndedIterator<Item = &Entry> {
    entries.iter().filter(|e| e.id > 0 && !e.paths.is_empty())
}

impl Index {
    fn new(snapshot: &Snapshot) -> Self {
        let mut index = Self {
            session: Id::unique(),
            query: String::new(),
            items: vec![],
            limited: false,
        };
        index.rebuild(snapshot);
        index
    }

    pub(super) fn refresh(&mut self, previous: &Snapshot, next: &Snapshot) {
        // Ordinary text deltas rarely affect paths. Keep click tokens intact
        // until the supplied sources actually change.
        fn keys(e: &Entry) -> (u64, &str, &[String]) {
            (e.id, &e.item_type, &e.paths)
        }
        if !sources(&previous.entries)
            .map(keys)
            .eq(sources(&next.entries).map(keys))
        {
            self.rebuild(next);
        }
    }

    fn rebuild(&mut self, snapshot: &Snapshot) {
        let root = Path::new(&snapshot.root);
        self.items.clear();
        self.limited = false;
        let mut seen: HashMap<String, usize> = HashMap::new();
        for entry in sources(&snapshot.entries).rev() {
            let change = entry.item_type == "fileChange";
            for raw in entry.paths.iter().take(24).rev() {
                let Some(path) = crate::file_preview::codex_project_reference(root, raw) else {
                    continue;
                };
                if let Some(&i) = seen.get(&path) {
                    let item = &mut self.items[i];
                    item.change |= change;
                    // A plain later mention remains the jump destination.
                    // Retain the newest actual coordinates for the inspector.
                    if !item.raw.contains(':') && raw.contains(':') {
                        item.raw.clone_from(raw);
                    }
                } else if self.items.len() == LIMIT {
                    // Older duplicate paths may still have a fileChange source.
                    self.limited = true;
                } else {
                    seen.insert(path.clone(), self.items.len());
                    self.items.push(Reference {
                        token: Id::unique(),
                        entry: entry.id,
                        raw: raw.clone(),
                        path,
                        change,
                    });
                }
            }
        }
    }

    fn matches(&self) -> impl Iterator<Item = &Reference> {
        let query = self.query.trim().to_lowercase();
        self.items
            .iter()
            .filter(move |item| query.is_empty() || item.path.to_lowercase().contains(&query))
    }

    pub(super) fn view<'a>(&'a self, panel: &Panel, narrow: bool) -> Element<'a, Message> {
        let mut rows = column![].spacing(5).padding([0, 10]).width(Length::Fill);
        let mut count = 0;
        for item in self.matches() {
            count += 1;
            let action = |command| Action::FileEntry(item.token.clone(), command);
            let insert = action(Command::Insert(panel.owner.clone()));
            let label = text(&item.path)
                .size(14)
                .wrapping(text::Wrapping::WordOrGlyph)
                .width(Length::Fill);
            let controls = row![
                text(if item.change {
                    "变更记录"
                } else {
                    "提及"
                })
                .size(12),
                control("预览", action(Command::Preview)),
                control("插入路径", insert.clone())
                    .on_press_maybe(panel.can_append().then_some(Message::Codex(insert))),
                control("定位", action(Command::Locate)),
            ]
            .spacing(5)
            .align_y(Alignment::Center);
            let content: Element<'_, Message> = if narrow {
                column![label, controls.wrap()].spacing(4).into()
            } else {
                row![label, controls]
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .into()
            };
            rows = rows.push(crate::widget_identity_scope::scope_key(
                (item.token.clone(), panel.owner.clone()),
                container(content)
                    .width(Length::Fill)
                    .padding([6, 8])
                    .style(container::rounded_box),
            ));
        }
        if count == 0 {
            rows = rows.push(
                text(if self.items.is_empty() {
                    "已加载的消息中暂无可用的项目文件引用。"
                } else {
                    "没有匹配的文件路径。"
                })
                .size(13),
            );
        }
        let title = format!(
            "会话文件 · {count}/{}{}",
            self.items.len(),
            if self.limited { "（最近）" } else { "" }
        );
        let filter = text_input("筛选项目路径…", &self.query)
            .id(FILTER)
            .size(13)
            .padding(6)
            .on_input(move |query| {
                Message::Codex(Action::FilesFilter(self.session.clone(), query))
            });
        let close = control("返回对话  Esc", Action::FilesClose(self.session.clone()));
        let header: Element<'_, Message> = if narrow {
            column![
                row![text(title).size(14).width(Length::Fill), close].align_y(Alignment::Center),
                filter
            ]
            .spacing(5)
            .into()
        } else {
            row![text(title).size(14), filter, close]
                .spacing(8)
                .align_y(Alignment::Center)
                .into()
        };
        column![header, scrollable(rows).id(LIST).height(Length::Fill)]
            .spacing(8)
            .into()
    }
}

impl Panel {
    pub(super) fn open_files(&mut self, scope: &Id) -> Task<Message> {
        self.refresh();
        if self.switching
            || scope != &self.navigation.scope
            || self.history
            || self.search.is_some()
            || self.image_path.is_some()
            || self.files.is_some()
            || self.close_confirmation.is_some()
        {
            return Task::none();
        }
        self.navigation.directory = false;
        self.files = Some(Index::new(&self.state));
        operation::focus(FILTER)
    }

    pub(super) fn file_action(&mut self, token: &Id, command: Command) -> Outcome {
        self.refresh();
        if self.switching || self.close_confirmation.is_some() {
            return Outcome::Ignore;
        }
        let Some(item) = self
            .files
            .as_ref()
            .and_then(|files| files.matches().find(|r| &r.token == token))
        else {
            return Outcome::Ignore;
        };
        match command {
            Command::Preview => return Outcome::Preview(self.state.root.clone(), item.raw.clone()),
            Command::Insert(owner) => {
                if owner != self.owner || !self.can_append() {
                    return Outcome::Ignore;
                }
                let path = item.path.clone();
                if !self.append_to_draft(&path, false) {
                    return Outcome::Ignore;
                }
            }
            Command::Locate => {
                self.reveal_entry(item.entry);
                self.files = None;
                return Outcome::Located;
            }
        }
        self.files = None;
        Outcome::FocusDraft
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex_workspace::{
        tests::{entry, snapshot},
        Anchor, MAX_PROMPT_BYTES,
    };
    use crate::file_preview::codex_project_reference;
    use iced::widget::text_editor;
    use std::sync::Arc;

    fn fixture() -> Snapshot {
        let mut state = snapshot("/project", Some("one"));
        let mut change = entry(9, "activity", "file");
        change.item_type = "fileChange".into();
        change.paths = vec![
            "src/lib.rs".into(),
            "./src/main.rs".into(),
            "../other.rs".into(),
        ];
        let mut reply = entry(3, "assistant", "stream");
        reply.paths = vec!["docs/说明.md".into(), "/project/src/main.rs:22:3".into()];
        let mut pending = entry(0, "user", "pending");
        pending.paths = vec!["other.png".into()];
        state.entries = vec![entry(7, "user", "q"), change, reply, pending];
        state.running = true;
        state
    }

    #[test]
    fn lexical_paths_require_unambiguous_project_references() {
        let resolve = |path: &str| codex_project_reference(Path::new("/project"), path);
        for raw in [
            "",
            ".",
            "/project",
            "./src/",
            " /project/src/a",
            "/project-alt/a",
            "/tmp/file",
            "../file",
            "src/../file",
            "./.git/config",
            "//project/src",
            "~/file",
            "./~/file",
            "ssh://example/f",
            "file:///project/src/a",
            "https://example/f",
            "C:\\file.txt",
            "src\\a",
            "file#foo",
            "a?b",
            "src/%2e%2e/f",
            "a\0b",
            "a\nb",
            "a\u{202e}b",
            "a\u{fff9}b",
            "a\u{2028}b",
            "a:0",
            "a:3:0",
            "a:3:4:5",
            "a:bad",
            "a:9999999999999999999999",
        ] {
            assert!(resolve(raw).is_none(), "{raw:?}");
        }
        assert!(resolve(&"x".repeat(2049)).is_none());
        assert!(codex_project_reference(Path::new("/"), "src/a").is_none());
        assert!(codex_project_reference(Path::new("project"), "src/a").is_none());
        for raw in [
            "./src/项目 a.rs:4",
            "src/项目 a.rs",
            "/project/src/项目 a.rs:3:5",
        ] {
            assert_eq!(resolve(raw).as_deref(), Some("src/项目 a.rs"));
        }
    }

    #[test]
    fn transcript_order_and_change_source_survive_dedup_filtering_and_limit() {
        let mut state = fixture();
        let mut index = Index::new(&state);
        assert_eq!(
            index
                .matches()
                .map(|r| (r.path.as_str(), r.entry, r.change))
                .collect::<Vec<_>>(),
            [
                ("src/main.rs", 3, true),
                ("docs/说明.md", 3, false),
                ("src/lib.rs", 9, true)
            ]
        );
        index.query = " MAIN ".into();
        assert_eq!(index.matches().count(), 1);
        assert_eq!(
            index.matches().next().unwrap().raw,
            "/project/src/main.rs:22:3"
        );
        let mut plain = entry(10, "assistant", "a newer mention without a line");
        plain.paths.push("src/main.rs".into());
        state.entries.push(plain);
        index.rebuild(&state);
        let file = index.matches().next().unwrap();
        assert_eq!(file.entry, 10);
        assert_eq!(file.raw, "/project/src/main.rs:22:3");
        state.entries[1].item_type = "activityGroup".into();
        index.rebuild(&state);
        assert!(!index.matches().next().unwrap().change);
        index.query.clear();
        state.entries[1].item_type = "fileChange".into();
        for n in 0..LIMIT {
            let mut item = entry(n as u64 + 100, "assistant", "item");
            item.paths = vec![format!("file-{n}.rs")];
            state.entries.push(item);
        }
        state
            .entries
            .last_mut()
            .unwrap()
            .paths
            .push("src/lib.rs".into());
        index.rebuild(&state);
        assert!(index.limited);
        assert_eq!(index.items.len(), LIMIT);
        assert_eq!(index.items[0].path, "src/lib.rs");
        assert!(index.items[0].change);
    }

    #[test]
    fn only_a_current_visible_reference_can_insert_preview_or_jump() {
        let mut p = Panel::new("/project".into());
        let mut state = fixture();
        p.apply_snapshot(Arc::new(state.clone()));
        let scope = p.navigation.scope.clone();
        let owner = p.owner.clone();
        p.draft.active.input = text_editor::Content::with_text("follow up");
        p.read(&scope, Some(Anchor { id: 7, inset: 0.0 }));
        let _ = p.open_files(&scope);
        assert!(matches!(p.escape_action(), Action::FilesClose(_)));
        let token = p.files.as_ref().unwrap().items[0].token.clone();
        let insert = Command::Insert(owner.clone());
        p.files.as_mut().unwrap().query = "lib.rs".into();
        for command in [Command::Preview, Command::Locate, insert.clone()] {
            assert!(matches!(p.file_action(&token, command), Outcome::Ignore));
        }
        p.files.as_mut().unwrap().query.clear();
        state.entries[2].text.push('!');
        p.apply_snapshot(Arc::new(state.clone()));
        assert!(
            matches!(p.file_action(&token, Command::Preview), Outcome::Preview(root, raw)
            if root == "/project" && raw == "/project/src/main.rs:22:3")
        );
        assert!(p.navigation.selected(7));
        assert_eq!(p.draft.active.input.text(), "follow up");
        assert!(matches!(
            p.file_action(&token, Command::Insert(Id::unique())),
            Outcome::Ignore
        ));
        state.approval = Some(jterm_core::codex_ide::Approval {
            token: 1,
            kind: "file".into(),
            text: String::new(),
            summary: String::new(),
            cwd: String::new(),
            command: String::new(),
            diff: String::new(),
            paths: vec![],
        });
        p.apply_snapshot(Arc::new(state.clone()));
        assert!(matches!(
            p.file_action(&token, insert.clone()),
            Outcome::Ignore
        ));
        assert_eq!(p.state.approval.as_ref().unwrap().token, 1);
        state.approval = None;
        p.apply_snapshot(Arc::new(state.clone()));
        assert!(matches!(p.file_action(&token, insert), Outcome::FocusDraft));
        assert!(p.files.is_none() && p.navigation.selected(7));
        assert_eq!(p.draft.active.input.text(), "follow up\n\nsrc/main.rs");
        assert_ne!(p.owner, owner);
        assert!(p.pending.is_none());
        let _ = p.open_files(&scope);
        assert!(matches!(
            p.file_action(&token, Command::Locate),
            Outcome::Ignore
        ));
        let current = p.files.as_ref().unwrap().items[0].token.clone();
        state.entries[2].paths.clear();
        p.apply_snapshot(Arc::new(state.clone()));
        assert!(matches!(
            p.file_action(&current, Command::Preview),
            Outcome::Ignore
        ));
        let current = p.files.as_ref().unwrap().items[0].token.clone();
        let _ = p.file_action(&current, Command::Locate);
        assert!(p.files.is_none() && p.navigation.selected(9));
        assert!(p.expanded.contains(&9));
        let _ = p.open_files(&scope);
        let token = p.files.as_ref().unwrap().items[0].token.clone();
        p.draft.active.input = text_editor::Content::with_text(&"x".repeat(MAX_PROMPT_BYTES));
        assert!(matches!(
            p.file_action(&token, Command::Insert(p.owner.clone())),
            Outcome::Ignore
        ));
        assert_eq!(p.draft.active.input.text().len(), MAX_PROMPT_BYTES);
        assert!(p.error.as_deref().unwrap().contains("128 KiB"));
        state.thread_id = Some("two".into());
        p.apply_snapshot(Arc::new(state));
        let _ = p.open_files(&scope);
        assert!(p.files.is_none());
        assert!(matches!(
            p.file_action(&token, Command::Locate),
            Outcome::Ignore
        ));
        assert!(p.navigation.anchor.is_none() && p.draft.is_empty());
    }
}
