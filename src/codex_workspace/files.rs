//! Project references already supplied by the current Codex conversation.
//! No path probing, directory enumeration or file reads when building this list.
use super::{control, Action, Message, Panel};
mod memory;
mod notes;
mod review;
mod timeline;
use iced::widget::{button, column, container, operation, row, scrollable, text, text_input, Id};
use iced::{Alignment, Element, Length, Task};
use jterm_core::codex_ide::{Entry, Snapshot};
pub(super) use memory::Memory;
pub(crate) use notes::NoteAction;
pub(super) use notes::{button_label, Note};
use std::{
    borrow::Cow,
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
};

pub(super) const FILTER: Id = Id::new("codex-file-filter");
pub(super) const LIST: Id = Id::new("codex-file-list");
const LIMIT: usize = 128;
const TIMELINE_PAGE_SIZE: usize = 24;
const MAX_PICKS: usize = 32;
const REVIEW: &str = "请只读审查以下位置涉及的改动，重点检查正确性、回归风险和缺失的测试。按严重程度列出有依据的问题，注明文件、行号和触发条件。若未发现问题，请说明剩余风险。不要修改文件。";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    All,
    Changes,
    TurnChanges,
    Pending,
    Notes,
    Picked,
    Timeline,
}

#[derive(Debug, Clone)]
pub(crate) enum Batch {
    Show(Scope),
    AddVisible,
    Clear,
    Append {
        owner: Id,
        review: bool,
    },
    Annotate(String),
    AppendNotes(Id),
    CopyChecklist,
    NextUnread,
    MarkAndAdvance,
    LocateTimeline(TimelineTarget),
    ReviewQuestion {
        question: u64,
        owner: Id,
        matches_only: bool,
    },
    TimelinePage(usize),
    ToggleCurrent,
    EndReview,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TimelineTarget {
    question: u64,
    path: Option<String>,
    entry: u64,
}

#[derive(Debug, Clone)]
pub(crate) enum Command {
    Preview,
    Locate,
    LocateChange,
    ToggleReviewed,
    Select(usize),
    Toggle,
    Insert(Id),
}

pub(super) enum Outcome {
    Ignore,
    Located,
    Selected,
    Preview(String, String),
    FocusDraft,
}

#[derive(Clone, PartialEq, Eq)]
struct Mention {
    entry: u64,
    raw: String,
}

impl Mention {
    fn target<'a>(&self, path: &'a str) -> Cow<'a, str> {
        // codex_project_reference rejects colons except for validated coordinates.
        match self.raw.split_once(':') {
            Some((_, location)) => Cow::Owned(format!("{path}:{location}")),
            None => Cow::Borrowed(path),
        }
    }
}

// This list outlives the Files pane, but never the active project and thread.
// Keep it separate from the live mention cursor, which may follow new output.
pub(super) struct Pick {
    path: String,
    mention: Mention,
}

impl Pick {
    fn add(picks: &mut Vec<Self>, item: &Reference) {
        if picks.len() < MAX_PICKS && !picks.iter().any(|p| p.path == item.path) {
            picks.push(Self {
                path: item.path.clone(),
                mention: item.current().clone(),
            });
        }
    }

    fn body(picks: &[Self], review: bool) -> String {
        let mut body = if review {
            format!("{REVIEW}\n\n")
        } else {
            String::new()
        };
        for (i, pick) in picks.iter().enumerate() {
            if i != 0 {
                body.push('\n');
            }
            body.push_str("- ");
            body.push_str(&pick.mention.target(&pick.path));
        }
        body
    }
}

// A reading mark belongs to one project path and the exact change record
// shown for it. Keep a compact fingerprint instead of copying diffs per file.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Change {
    entry: u64,
    fingerprint: u64,
    resumable: bool,
}

pub(super) type Reviews = HashMap<String, Change>;

fn change_record(entry: &Entry) -> Option<&Entry> {
    (entry.kind == "activity" && entry.item_type == "fileChange").then_some(entry)
}

impl Change {
    fn toggle_review(self, path: &str, reviews: &mut Reviews) {
        if reviews.remove(path) != Some(self) {
            reviews.insert(path.to_owned(), self);
        }
    }

    fn complete_details(entry: &Entry) -> bool {
        // The projected activity includes its one-line summary before the patch.
        let details = entry
            .details
            .strip_prefix(&entry.text)
            .unwrap_or(&entry.details)
            .trim_start();
        // The core strips CRs after clipping each diff. An ellipsis can be
        // inside a multi-file preview that lacks the normal size warning.
        if details.trim().is_empty() || details.contains('…') {
            return false;
        }
        // In formatted multi-file changes, a section with only the header
        // cannot distinguish different revisions of that file.
        !details.starts_with("--- ")
            || details.split("\n\n--- ").all(|section| {
                section
                    .split_once('\n')
                    .is_some_and(|(_, body)| !body.trim().is_empty())
            })
    }

    fn of(entry: &Entry) -> Self {
        let mut hasher = DefaultHasher::new();
        (&entry.status, &entry.text, &entry.details, &entry.paths).hash(&mut hasher);
        Self {
            entry: entry.id,
            fingerprint: hasher.finish(),
            // The core may only expose the beginning of a large change.
            // A new client-side id cannot prove that its hidden tail matches.
            resumable: entry.status == "completed"
                && Self::complete_details(entry)
                && !entry.text.contains("差异预览已达上限")
                && !entry.text.contains("仅统计前 24 项")
                && !entry.text.contains("仅索引前 24 个路径"),
        }
    }
}

struct Reference {
    token: Id,
    path: String,
    change: Option<Change>,
    turn_change: bool,
    // Newest first, in transcript order. Older pages can have larger ids.
    mentions: Vec<Mention>,
    selected: Option<usize>,
}

impl Reference {
    fn current(&self) -> &Mention {
        &self.mentions[self.selected.unwrap_or(0)]
    }

    fn reviewed(&self, reviews: &Reviews) -> bool {
        self.change
            .is_some_and(|change| reviews.get(&self.path) == Some(&change))
    }

    fn matches(&self, scope: Scope, query: &str, reviews: &Reviews, notes: &[Note]) -> bool {
        let included = match scope {
            Scope::Timeline => false,
            Scope::Changes => self.change.is_some(),
            Scope::TurnChanges => self.turn_change,
            Scope::Pending => self.change.is_some() && !self.reviewed(reviews),
            Scope::Notes => {
                return self.change.is_some()
                    && notes
                        .iter()
                        .any(|note| note.path == self.path && note.matches(query));
            }
            Scope::All | Scope::Picked => true,
        };
        included && (query.is_empty() || self.path.to_lowercase().contains(query))
    }

    fn add(&mut self, entry: u64, raw: &str) {
        // A message may cite the same file in several forms. Prefer its
        // last explicit location, never coordinates from another message.
        if let Some(existing) = self.mentions.iter_mut().find(|m| m.entry == entry) {
            if !existing.raw.contains(':') && raw.contains(':') {
                raw.clone_into(&mut existing.raw);
            }
        } else {
            self.mentions.push(Mention {
                entry,
                raw: raw.into(),
            });
        }
    }
}

pub(super) struct Index {
    pub(super) session: Id,
    query: String,
    scope: Scope,
    batch: Id,
    items: Vec<Reference>,
    timeline: timeline::Timeline,
    timeline_page: usize,
    // Keep the regular path filter intact while browsing older revisions.
    other_query: String,
    timeline_target: Option<(TimelineTarget, usize)>,
    limited: bool,
    editor: Option<notes::Editor>,
    review: Option<review::Current>,
}

fn sources(entries: &[Entry]) -> impl DoubleEndedIterator<Item = &Entry> {
    // Pathless questions still move the current-turn boundary. The pending
    // local echo has no durable id and cannot start a new turn.
    entries
        .iter()
        .filter(|e| super::FindScope::Questions.includes(e) || (e.id > 0 && !e.paths.is_empty()))
}

impl Index {
    fn new(snapshot: &Snapshot) -> Self {
        let mut index = Self {
            session: Id::unique(),
            query: String::new(),
            scope: Scope::All,
            batch: Id::unique(),
            items: vec![],
            timeline: timeline::Timeline::default(),
            timeline_page: 0,
            other_query: String::new(),
            timeline_target: None,
            limited: false,
            editor: None,
            review: None,
        };
        index.rebuild(snapshot);
        index
    }

    pub(super) fn set_query(&mut self, query: String) {
        if self.scope == Scope::Timeline {
            self.timeline_page = 0;
        }
        self.query = query;
        self.retire_actions();
    }

    fn retire_actions(&mut self) {
        self.batch = Id::unique();
        for item in &mut self.items {
            item.token = Id::unique();
        }
    }

    fn prune(&self, picks: &mut Vec<Pick>, reviews: &mut Reviews) {
        picks.retain(|p| {
            self.items
                .iter()
                .any(|r| r.path == p.path && r.mentions.contains(&p.mention))
        });
        reviews.retain(|path, seen| {
            self.items
                .iter()
                .any(|r| &r.path == path && r.change == Some(*seen))
        });
    }

    fn rebuild(&mut self, snapshot: &Snapshot) {
        let was_limited = self.limited;
        let root = Path::new(&snapshot.root);
        let selected: HashMap<_, _> = self
            .items
            .drain(..)
            .filter_map(|item| Some((item.path, item.mentions[item.selected?].entry)))
            .collect();
        self.limited = false;
        let mut seen: HashMap<String, usize> = HashMap::new();
        // Traverse in transcript order, never by numeric id. If the question
        // has already fallen out of history, don't guess which turn is current.
        let mut after_question = super::questions(&snapshot.entries).next_back().is_some();
        for entry in sources(&snapshot.entries).rev() {
            if super::FindScope::Questions.includes(entry) {
                after_question = false;
            }
            let change = change_record(entry).map(Change::of);
            let turn_change = change.is_some() && after_question;
            for raw in entry.paths.iter().take(24).rev() {
                let Some(path) = crate::file_preview::codex_project_reference(root, raw) else {
                    continue;
                };
                if let Some(&i) = seen.get(&path) {
                    let item = &mut self.items[i];
                    // Newest-first: a later prose mention must not mask a
                    // change, and a prepended page cannot supersede it.
                    item.change = item.change.or(change);
                    item.turn_change |= turn_change;
                    item.add(entry.id, raw);
                } else if self.items.len() == LIMIT {
                    // Older duplicate paths may still have a fileChange source.
                    self.limited = true;
                } else {
                    seen.insert(path.clone(), self.items.len());
                    self.items.push(Reference {
                        token: Id::unique(),
                        mentions: vec![Mention {
                            entry: entry.id,
                            raw: raw.clone(),
                        }],
                        selected: None,
                        path,
                        change,
                        turn_change,
                    });
                }
            }
        }
        // A streaming diff changes the reading mark, but not the question's
        // list of files. Keep pressed timeline buttons alive across such
        // updates while still refreshing individual file tokens and reviews.
        if self.scope == Scope::Timeline {
            let previous = std::mem::take(&mut self.timeline);
            let reading = self.reviewing();
            self.rebuild_timeline(snapshot);
            if reading || was_limited != self.limited || previous != self.timeline {
                self.batch = Id::unique();
            }
        } else {
            self.batch = Id::unique();
        }
        self.refresh_review();
        for item in &mut self.items {
            if let Some(id) = selected.get(&item.path) {
                item.selected = item.mentions.iter().position(|m| m.entry == *id);
            }
        }
    }

    // Only an open timeline needs the normalized question bodies. A panel
    // with saved notes or a reading mark may also rebuild the file index.
    fn rebuild_timeline(&mut self, snapshot: &Snapshot) {
        let root = Path::new(&snapshot.root);
        let indexed: std::collections::HashSet<_> =
            self.items.iter().map(|f| f.path.as_str()).collect();
        self.timeline = timeline::Timeline::collect(
            snapshot.entries.iter().map(|e| timeline::Row {
                id: e.id,
                kind: &e.kind,
                item_type: &e.item_type,
                text: &e.text,
                paths: &e.paths,
            }),
            |raw| {
                let path = crate::file_preview::codex_project_reference(root, raw)?;
                indexed.contains(path.as_str()).then_some(path)
            },
        );
        if let Some((target, _)) = self.timeline_target.take() {
            // Incoming changes may push a read-only target onto the next
            // page. Keep reading and move the return link with the target.
            let mut offset = 0;
            for group in self.timeline.filter(&self.query) {
                if group.question_id == target.question {
                    let location = match &target.path {
                        Some(path) => group
                            .files
                            .iter()
                            .position(|row| *row == (path.as_str(), target.entry)),
                        None => Some(
                            (self.timeline_page * TIMELINE_PAGE_SIZE)
                                .saturating_sub(offset)
                                .min(group.matches - 1),
                        ),
                    };
                    if let Some(at) = location {
                        self.timeline_page = (offset + at) / TIMELINE_PAGE_SIZE;
                        self.timeline_target = Some((target, group.number));
                    }
                    break;
                }
                offset += group.matches;
            }
        }
    }

    fn matches<'a>(
        &'a self,
        reviews: &'a Reviews,
        notes: &'a [Note],
    ) -> impl Iterator<Item = &'a Reference> {
        let query = self.query.trim().to_lowercase();
        self.items
            .iter()
            .filter(move |item| item.matches(self.scope, &query, reviews, notes))
    }

    fn visible<'a>(
        &'a self,
        picks: &[Pick],
        reviews: &'a Reviews,
        notes: &'a [Note],
    ) -> Vec<&'a Reference> {
        if self.scope != Scope::Picked {
            return self.matches(reviews, notes).collect();
        }
        let query = self.query.trim().to_lowercase();
        picks
            .iter()
            .filter_map(|p| {
                self.items
                    .iter()
                    .find(|r| r.path == p.path && r.matches(self.scope, &query, reviews, notes))
            })
            .collect()
    }

    fn toolbar<'a>(
        &self,
        panel: &Panel,
        visible: &[&Reference],
        changes: usize,
    ) -> Element<'a, Message> {
        let picks = &panel.file_picks;
        let count = picks.len();
        let notes = panel.file_notes.len();
        let valid = panel
            .file_notes
            .iter()
            .filter(|note| note.is_current())
            .count();
        let remaining = MAX_PICKS - count;
        let available = if self.scope == Scope::Picked || remaining == 0 {
            0
        } else {
            visible
                .iter()
                .filter(|item| !picks.iter().any(|p| p.path == item.path))
                .take(remaining + 1)
                .count()
        };
        let add_label = if available > remaining {
            format!("加选前 {remaining} 项")
        } else {
            "选中当前列表".to_owned()
        };
        let can_append = count > 0 && panel.can_append();
        let action = |label: String, batch, enabled: bool, active: bool| {
            button(text(label).size(13))
                .padding([5, 8])
                .style(if active {
                    button::primary
                } else {
                    button::secondary
                })
                .on_press_maybe(
                    enabled.then(|| Message::Codex(Action::FileBatch(self.batch.clone(), batch))),
                )
        };
        let scope = |label: &str, target| {
            action(
                label.to_owned(),
                Batch::Show(target),
                true,
                self.scope == target,
            )
        };
        let append = |label: &str, review| {
            action(
                label.to_owned(),
                Batch::Append {
                    owner: panel.owner.clone(),
                    review,
                },
                can_append,
                false,
            )
        };
        let scopes = row![
            scope("全部", Scope::All),
            scope("仅变更", Scope::Changes),
            scope("本轮变更", Scope::TurnChanges),
            scope("按提问", Scope::Timeline),
            scope("待审查", Scope::Pending),
            scope(&format!("批注 {notes}/{}", notes::MAX_NOTES), Scope::Notes),
            scope(&format!("已选 {count}/{MAX_PICKS}"), Scope::Picked),
        ]
        .spacing(5)
        .align_y(Alignment::Center);
        if self.scope == Scope::Timeline {
            return crate::widget_identity_scope::scope_key(self.batch.clone(), scopes.wrap());
        }
        crate::widget_identity_scope::scope_key(
            (self.batch.clone(), panel.owner.clone(), can_append),
            scopes.push(iced::widget::tooltip(
                    action(
                        format!("复制审查清单 · 全部 {changes} 项"),
                        Batch::CopyChecklist,
                        changes > 0,
                        false
                    ),
                    text("复制全部已索引变更路径、已阅标记和有效批注为 Markdown，不受筛选影响，不含差异正文。").size(12),
                    iced::widget::tooltip::Position::Top,
                )
                .style(container::rounded_box))
                .push(action(add_label, Batch::AddVisible, available > 0, false))
                .push(action("清空已选".into(), Batch::Clear, count > 0, false))
                .push(append("插入已选", false))
                .push(append("生成审查草稿", true))
                .push((notes > 0).then(|| action(
                    format!("汇总有效批注 ({valid})"),
                    Batch::AppendNotes(panel.owner.clone()),
                    valid > 0 && panel.can_append(),
                    false,
                )))
            .wrap(),
        )
    }

    fn timeline_number(&self, target: &TimelineTarget) -> Option<usize> {
        self.timeline
            .page(&self.query, self.timeline_page, TIMELINE_PAGE_SIZE)
            .groups
            .into_iter()
            .find(|g| {
                g.question_id == target.question
                    && match &target.path {
                        Some(path) => g.files.contains(&(path.as_str(), target.entry)),
                        None => target.entry == target.question,
                    }
            })
            .map(|g| g.number)
    }

    fn timeline_view<'a>(&'a self, panel: &'a Panel) -> Element<'a, Message> {
        let page = self
            .timeline
            .page(&self.query, self.timeline_page, TIMELINE_PAGE_SIZE);
        let limit = if self.limited {
            "最近 128 个路径"
        } else {
            "已加载的变更"
        };
        let header = row![
            text(format!(
                "{} 问 · {} 项 · {limit}",
                page.questions, page.locations
            ))
            .size(14)
            .width(Length::Fill),
            control("返回对话  Esc", Action::FilesClose(self.session.clone())),
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        let filter = text_input("提问、路径或 #3 src/…", &self.query)
            .id(FILTER)
            .size(13)
            .padding(6)
            .on_input(move |query| {
                Message::Codex(Action::FilesFilter(self.session.clone(), query))
            });
        let mut rows = column![].spacing(8).padding([0, 10]).width(Length::Fill);
        let pager = (page.pages > 1).then(|| {
            let turn_page = |label: &'static str, target: Option<usize>| {
                button(text(label).size(13))
                    .padding([4, 6])
                    .style(button::secondary)
                    .on_press_maybe(target.map(|page| {
                        Message::Codex(Action::FileBatch(
                            self.batch.clone(),
                            Batch::TimelinePage(page),
                        ))
                    }))
            };
            crate::widget_identity_scope::scope_key(
                self.batch.clone(),
                row![
                    turn_page("上一页", page.index.checked_sub(1)),
                    text(format!("{} / {}", page.index + 1, page.pages)).size(13),
                    turn_page(
                        "下一页",
                        (page.index + 1 < page.pages).then_some(page.index + 1)
                    ),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
        });
        if page.groups.is_empty() {
            rows = rows.push(
                text(if self.query.trim().is_empty() {
                    "已加载的提问中暂无文件变更记录。"
                } else {
                    "没有匹配的提问或路径。"
                })
                .size(13),
            );
        }
        for group in page.groups {
            let count = if group.matches == group.total {
                group.total.to_string()
            } else {
                format!("{} / {}", group.matches, group.total)
            };
            let question = Action::FileBatch(
                self.batch.clone(),
                Batch::LocateTimeline(TimelineTarget {
                    question: group.question_id,
                    path: None,
                    entry: group.question_id,
                }),
            );
            let review = |matches_only: bool| {
                let (label, hint) = if matches_only {
                    (
                        format!("审查匹配 {}", group.matches),
                        "只把本问匹配的文件加入只读审查草稿，跨页汇总，不发送",
                    )
                } else {
                    (
                        format!("整组审查 {}", group.total),
                        "把整组文件加入只读审查草稿，包含其他页和筛选隐藏的路径，不发送",
                    )
                };
                let button = button(text(label).size(13))
                    .padding([4, 6])
                    .style(button::secondary)
                    .on_press_maybe(panel.can_append().then(|| {
                        Message::Codex(Action::FileBatch(
                            self.batch.clone(),
                            Batch::ReviewQuestion {
                                question: group.question_id,
                                owner: panel.owner.clone(),
                                matches_only,
                            },
                        ))
                    }));
                iced::widget::tooltip(
                    button,
                    text(hint).size(12),
                    iced::widget::tooltip::Position::Top,
                )
                .style(container::rounded_box)
            };
            let heading = row![
                text(format!("第 {} 问 · {count} 个文件", group.number))
                    .size(14)
                    .width(Length::Fill),
                control("看提问", question).padding([4, 6]),
            ]
            .spacing(6)
            .align_y(Alignment::Center);
            // A compact panel has room for two actions per line.
            let mut card = if group.matches < group.total {
                column![heading, row![review(false), review(true)].spacing(6)]
            } else {
                column![heading.push(review(false))]
            }
            .spacing(6)
            .push(
                container(text(group.preview).size(13).wrapping(text::Wrapping::None))
                    .clip(true)
                    .width(Length::Fill),
            );
            for (path, entry) in group.files {
                let target = TimelineTarget {
                    question: group.question_id,
                    path: Some(path.to_owned()),
                    entry,
                };
                let locate = Action::FileBatch(self.batch.clone(), Batch::LocateTimeline(target));
                card = card.push(
                    row![
                        text(path)
                            .size(14)
                            .wrapping(text::Wrapping::WordOrGlyph)
                            .width(Length::Fill),
                        control("定位变更", locate).padding([4, 6])
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                );
            }
            rows = rows.push(crate::widget_identity_scope::scope_key(
                (
                    self.batch.clone(),
                    group.question_id,
                    panel.owner.clone(),
                    panel.can_append(),
                ),
                container(card)
                    .padding([8, 10])
                    .width(Length::Fill)
                    .style(container::rounded_box),
            ));
        }
        column![
            header,
            self.toolbar(panel, &[], 0),
            filter,
            pager,
            scrollable(rows).id(LIST).height(Length::Fill),
        ]
        .spacing(8)
        .into()
    }

    pub(super) fn view<'a>(&'a self, panel: &'a Panel, narrow: bool) -> Element<'a, Message> {
        if self.scope == Scope::Timeline {
            return self.timeline_view(panel);
        }
        let mut rows = column![].spacing(5).padding([0, 10]).width(Length::Fill);
        let visible = self.visible(&panel.file_picks, &panel.file_reviews, &panel.file_notes);
        let detached = self.detached(&panel.file_notes);
        let count = visible.len() + detached.len();
        let changes = self
            .items
            .iter()
            .filter(|item| item.change.is_some())
            .count();
        let toolbar = self.toolbar(panel, &visible, changes);
        for item in visible {
            let action = |command| Action::FileEntry(item.token.clone(), command);
            let insert = action(Command::Insert(panel.owner.clone()));
            let picked = panel.file_picks.iter().find(|p| p.path == item.path);
            let mut name = item.current().target(&item.path);
            if let Some(pick) = picked {
                let frozen = pick.mention.target(&item.path);
                if self.scope == Scope::Picked {
                    name = frozen;
                } else if name != frozen {
                    name.to_mut().push_str(&format!("\n已选：{frozen}"));
                }
            }
            let label = text(name)
                .size(14)
                .wrapping(text::Wrapping::WordOrGlyph)
                .width(Length::Fill);
            let saved = panel.file_notes.iter().find(|note| note.path == item.path);
            let mut controls = if item.change.is_some() {
                let reviewed = item.reviewed(&panel.file_reviews);
                row![
                    control("看变更", action(Command::LocateChange)).padding([4, 6]),
                    button(text(if reviewed { "已阅" } else { "未阅" }).size(13))
                        .padding([4, 6])
                        .style(if reviewed {
                            button::primary
                        } else {
                            button::secondary
                        })
                        .on_press(Message::Codex(action(Command::ToggleReviewed))),
                    self.note_button(&item.path, saved, panel.file_notes.len()),
                ]
            } else {
                row![text("提及").size(12)]
            }
            .spacing(5)
            .align_y(Alignment::Center);
            let total = item.mentions.len();
            if total > 1 && self.scope != Scope::Picked {
                let pos = item.selected.unwrap_or(0);
                let step = |label: &'static str, target: Option<usize>| {
                    button(text(label).size(12))
                        .padding([4, 6])
                        .style(button::secondary)
                        .on_press_maybe(target.map(|i| Message::Codex(action(Command::Select(i)))))
                };
                controls = controls.push(
                    row![
                        step("上一处", (pos + 1 < total).then_some(pos + 1)),
                        text(format!("{}/{total}", total - pos)).size(12),
                        step("下一处", pos.checked_sub(1)),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                );
            }
            let controls = controls
                .push(
                    button(
                        text(if picked.is_some() {
                            "取消选择"
                        } else {
                            "选择"
                        })
                        .size(13),
                    )
                    .padding([6, 8])
                    .style(if picked.is_some() {
                        button::primary
                    } else {
                        button::secondary
                    })
                    .on_press_maybe(
                        (picked.is_some() || panel.file_picks.len() < MAX_PICKS)
                            .then(|| Message::Codex(action(Command::Toggle))),
                    ),
                )
                .push(control("预览", action(Command::Preview)))
                .push(
                    control("插入路径", insert.clone())
                        .on_press_maybe(panel.can_append().then_some(Message::Codex(insert))),
                )
                .push(control("定位", action(Command::Locate)));
            let content: Element<'_, Message> = if narrow {
                column![label, controls.wrap()].spacing(4).into()
            } else {
                row![label, controls]
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .into()
            };
            let content = column![content, saved.map(Note::preview)].spacing(4);
            rows = rows.push(crate::widget_identity_scope::scope_key(
                (item.token.clone(), panel.owner.clone()),
                container(content)
                    .width(Length::Fill)
                    .padding([6, 8])
                    .style(container::rounded_box),
            ));
        }
        for note in detached {
            rows = rows.push(self.detached_row(note));
        }
        if count == 0 {
            rows = rows.push(
                text(
                    if self.scope == Scope::TurnChanges
                        && super::questions(&panel.state.entries).next().is_none()
                    {
                        "已加载的消息中没有已确认的提问，无法确定本轮变更。"
                    } else if self.scope == Scope::TurnChanges && self.query.trim().is_empty() {
                        "本轮暂无文件变更记录。"
                    } else if self.scope == Scope::Pending && changes == 0 {
                        "已加载的消息中暂无文件变更记录。"
                    } else if self.scope == Scope::Pending && panel.file_reviews.len() == changes {
                        "所有变更文件均已阅。可在「仅变更」中点「已阅」恢复待审查状态。"
                    } else if self.scope == Scope::Notes && panel.file_notes.is_empty() {
                        "在变更文件旁点「写批注」，可将多条批注汇总成后续问题。"
                    } else if self.scope == Scope::Notes {
                        "没有匹配的批注或文件路径。"
                    } else if self.items.is_empty() {
                        "已加载的消息中暂无可用的项目文件引用。"
                    } else if self.scope == Scope::Picked && panel.file_picks.is_empty() {
                        "尚未选择文件。请在「全部」或「仅变更」中选择要插入草稿的位置。"
                    } else {
                        "没有匹配的文件路径。"
                    },
                )
                .size(13),
            );
        }
        let title = format!(
            "会话文件 · {count}/{}{} · 已阅 {}/{changes}",
            if self.scope == Scope::Notes {
                panel.file_notes.len()
            } else {
                self.items.len()
            },
            if self.limited && self.scope != Scope::Notes {
                "（最近）"
            } else {
                ""
            },
            panel.file_reviews.len(),
        );
        let placeholder = if self.scope == Scope::Notes {
            "筛选批注正文或项目路径…"
        } else {
            "筛选项目路径…"
        };
        let filter = text_input(placeholder, &self.query)
            .id(FILTER)
            .size(13)
            .padding(6)
            .on_input(move |query| {
                Message::Codex(Action::FilesFilter(self.session.clone(), query))
            });
        let close = control("返回对话  Esc", Action::FilesClose(self.session.clone()));
        let next = self.next_button(changes > panel.file_reviews.len());
        let header: Element<'_, Message> = if narrow {
            column![
                row![text(title).size(14).width(Length::Fill), close].align_y(Alignment::Center),
                row![filter, next].spacing(6).align_y(Alignment::Center)
            ]
            .spacing(5)
            .into()
        } else {
            row![text(title).size(14), next, filter, close]
                .spacing(8)
                .align_y(Alignment::Center)
                .into()
        };
        let contents = column![
            header,
            toolbar,
            scrollable(rows).id(LIST).height(Length::Fill)
        ]
        .spacing(8);
        self.with_editor(contents.into(), &panel.file_notes)
    }
}

impl Panel {
    fn refresh_files(&mut self, next: &Snapshot) {
        // Ordinary text deltas rarely affect paths. Keep click tokens intact
        // until the supplied sources actually change.
        fn keys(e: &Entry) -> (u64, &str, &str, &[String], Option<&Entry>) {
            // A change can complete or receive a new diff without a path
            // change. Ignore unrelated streamed prose and command output.
            let evidence =
                change_record(e).or_else(|| super::FindScope::Questions.includes(e).then_some(e));
            (e.id, &e.kind, &e.item_type, &e.paths, evidence)
        }
        if (self.files.is_none()
            && self.file_picks.is_empty()
            && self.file_reviews.is_empty()
            && self.file_notes.is_empty())
            || sources(&self.state.entries)
                .map(keys)
                .eq(sources(&next.entries).map(keys))
        {
            return;
        }
        if let Some(files) = &mut self.files {
            files.rebuild(next);
            files.prune(&mut self.file_picks, &mut self.file_reviews);
            files.refresh_notes(&mut self.file_notes);
        } else {
            // Evicted or changed mentions cannot be resurrected on reopening.
            let mut index = Index::new(next);
            index.prune(&mut self.file_picks, &mut self.file_reviews);
            index.refresh_notes(&mut self.file_notes);
        }
    }

    pub(super) fn file_batch(&mut self, token: &Id, batch: Batch) -> Task<Message> {
        self.refresh();
        if self.switching || self.close_confirmation.is_some() {
            return Task::none();
        }
        let Some(files) = self
            .files
            .as_mut()
            .filter(|f| &f.batch == token && !f.editing())
        else {
            return Task::none();
        };
        match batch {
            Batch::TimelinePage(destination) => {
                if files.scope != Scope::Timeline || files.reviewing() {
                    return Task::none();
                }
                let page =
                    files
                        .timeline
                        .page(&files.query, files.timeline_page, TIMELINE_PAGE_SIZE);
                if page.index.abs_diff(destination) != 1 || destination >= page.pages {
                    return Task::none();
                }
                files.timeline_page = destination;
            }
            Batch::ReviewQuestion {
                question,
                owner,
                matches_only,
            } => {
                if files.scope != Scope::Timeline || files.reviewing() || owner != self.owner {
                    return Task::none();
                }
                let page =
                    files
                        .timeline
                        .page(&files.query, files.timeline_page, TIMELINE_PAGE_SIZE);
                if !page.groups.iter().any(|g| g.question_id == question) {
                    return Task::none();
                }
                let body = files.timeline.review_draft(
                    question,
                    matches_only.then_some(files.query.as_str()),
                    REVIEW,
                    &self.draft.active.input.text(),
                );
                if !self.can_append() {
                    return Task::none();
                }
                match body {
                    Ok(text) if self.append_to_draft(&text, false) => {
                        self.files = None;
                        return operation::focus(self.owner.clone());
                    }
                    Err(reason) => self.error = Some(reason.into()),
                    _ => {}
                }
                return Task::none();
            }
            Batch::LocateTimeline(target) => {
                if files.scope != Scope::Timeline || files.reviewing() {
                    return Task::none();
                }
                let Some(number) = files.timeline_number(&target) else {
                    return Task::none();
                };
                let entry = target.entry;
                files.timeline_target = Some((target, number));
                files.session = Id::unique();
                files.retire_actions();
                self.reveal_entry(entry);
                return Task::none();
            }
            _ if files.scope == Scope::Timeline
                && !matches!(batch, Batch::Show(_) | Batch::EndReview) =>
            {
                return Task::none()
            }
            Batch::NextUnread | Batch::MarkAndAdvance | Batch::ToggleCurrent | Batch::EndReview => {
                return self.review_step(batch);
            }
            Batch::Annotate(path) => {
                return files.edit_note(
                    &path,
                    &self.file_notes,
                    &self.file_picks,
                    &self.file_reviews,
                );
            }
            _ if files.reviewing() => return Task::none(),
            Batch::Show(scope) => {
                if (scope == Scope::Timeline) != (files.scope == Scope::Timeline) {
                    std::mem::swap(&mut files.query, &mut files.other_query);
                    files.session = Id::unique();
                    if scope == Scope::Timeline {
                        files.rebuild_timeline(&self.state);
                    } else {
                        files.timeline = timeline::Timeline::default();
                    }
                }
                if matches!(scope, Scope::Picked | Scope::Notes) {
                    // Always reveal all picked references from filtered results.
                    files.query.clear();
                }
                files.scope = scope;
            }
            Batch::AddVisible if files.scope != Scope::Picked => {
                for item in files.matches(&self.file_reviews, &self.file_notes) {
                    Pick::add(&mut self.file_picks, item);
                    if self.file_picks.len() == MAX_PICKS {
                        break;
                    }
                }
            }
            Batch::AddVisible => return Task::none(),
            Batch::Clear => self.file_picks.clear(),
            Batch::CopyChecklist => {
                return files
                    .checklist(&self.file_reviews, &self.file_notes)
                    .map_or_else(Task::none, iced::clipboard::write);
            }
            Batch::AppendNotes(owner) => {
                if owner != self.owner || !self.can_append() {
                    return Task::none();
                }
                if let Some(body) = notes::body(&self.file_notes) {
                    if self.append_to_draft(&body, false) {
                        self.files = None;
                        return operation::focus(self.owner.clone());
                    }
                }
                return Task::none();
            }
            Batch::Append { owner, review } => {
                if self.file_picks.is_empty() || owner != self.owner || !self.can_append() {
                    return Task::none();
                }
                let body = Pick::body(&self.file_picks, review);
                if self.append_to_draft(&body, false) {
                    self.file_picks.clear();
                    self.files = None;
                    return operation::focus(self.owner.clone());
                }
                return Task::none();
            }
        }
        // Scope changes can make controls for the same path act on a frozen
        // location instead of the live cursor. Retire both pressed and queued actions.
        files.retire_actions();
        operation::snap_to(LIST, operation::RelativeOffset::START)
    }

    pub(super) fn open_files(&mut self, scope: &Id) -> Task<Message> {
        self.refresh();
        if self.switching
            || self.review_memory.is_loading()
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
        let Some(files) = self
            .files
            .as_mut()
            .filter(|f| !f.editing() && !f.reviewing())
        else {
            return Outcome::Ignore;
        };
        let scope = files.scope;
        let query = files.query.trim().to_lowercase();
        let Some(item) = files.items.iter_mut().find(|r| {
            &r.token == token && r.matches(scope, &query, &self.file_reviews, &self.file_notes)
        }) else {
            return Outcome::Ignore;
        };
        let picked = self.file_picks.iter().position(|p| p.path == item.path);
        let mention = match scope {
            Scope::Picked => {
                let Some(i) = picked else {
                    return Outcome::Ignore;
                };
                &self.file_picks[i].mention
            }
            _ => item.current(),
        };
        match command {
            Command::ToggleReviewed => {
                let Some(change) = item.change else {
                    return Outcome::Ignore;
                };
                change.toggle_review(&item.path, &mut self.file_reviews);
                item.token = Id::unique();
                files.batch = Id::unique();
                return Outcome::Selected;
            }
            Command::Toggle => {
                if let Some(i) = picked {
                    self.file_picks.remove(i);
                } else if self.file_picks.len() < MAX_PICKS {
                    Pick::add(&mut self.file_picks, item);
                } else {
                    return Outcome::Ignore;
                }
                item.token = Id::unique();
                files.batch = Id::unique();
                return Outcome::Selected;
            }
            Command::Select(pos) => {
                if scope == Scope::Picked
                    || pos >= item.mentions.len()
                    || pos.abs_diff(item.selected.unwrap_or(0)) != 1
                {
                    return Outcome::Ignore;
                }
                item.selected = Some(pos);
                files.batch = Id::unique();
                // A delayed preview or jump must not act on a different mention.
                item.token = Id::unique();
                return Outcome::Selected;
            }
            Command::Preview => {
                return Outcome::Preview(self.state.root.clone(), mention.raw.clone())
            }
            Command::Insert(owner) => {
                let path = item.path.clone();
                if owner != self.owner || !self.can_append() {
                    return Outcome::Ignore;
                }
                if !self.append_to_draft(&path, false) {
                    return Outcome::Ignore;
                }
            }
            Command::Locate | Command::LocateChange => {
                let entry = if matches!(command, Command::LocateChange) {
                    let Some(change) = item.change else {
                        return Outcome::Ignore;
                    };
                    change.entry
                } else {
                    mention.entry
                };
                self.reveal_entry(entry);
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
        tests::{entry, sized_draft, snapshot},
        Anchor, MAX_PROMPT_BYTES,
    };
    use crate::file_preview::codex_project_reference;
    use iced::widget::text_editor;
    use std::sync::Arc;

    pub(super) fn fixture() -> Snapshot {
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

    pub(super) fn files_open(state: &Snapshot) -> Panel {
        let mut p = Panel::new(state.root.clone());
        p.apply_snapshot(Arc::new(state.clone()));
        let _ = p.open_files(&p.navigation.scope.clone());
        p
    }

    pub(super) fn batch(p: &mut Panel, command: Batch) {
        let token = p.files.as_ref().unwrap().batch.clone();
        let _ = p.file_batch(&token, command);
    }

    fn token(p: &Panel, index: usize) -> Id {
        p.files.as_ref().unwrap().items[index].token.clone()
    }

    pub(super) fn visible_paths(p: &Panel) -> Vec<&str> {
        p.files
            .as_ref()
            .unwrap()
            .visible(&p.file_picks, &p.file_reviews, &p.file_notes)
            .into_iter()
            .map(|r| r.path.as_str())
            .collect()
    }

    #[test]
    fn change_jump_uses_the_latest_activity_even_with_a_frozen_earlier_mention() {
        let mut s = fixture();
        // Older history can carry higher numeric IDs than the latest change.
        let mut earlier = s.entries[1].clone();
        earlier.id = 99;
        earlier.paths = vec!["src/main.rs:7".into()];
        s.entries.insert(0, earlier);
        let mut p = files_open(&s);
        for command in [Command::LocateChange, Command::ToggleReviewed] {
            assert!(matches!(
                p.file_action(&token(&p, 1), command),
                Outcome::Ignore
            ));
        }
        for command in [Command::Select(1), Command::Select(2), Command::Toggle] {
            assert!(matches!(
                p.file_action(&token(&p, 0), command),
                Outcome::Selected
            ));
        }
        batch(&mut p, Batch::Show(Scope::Picked));
        let jump = token(&p, 0);
        assert!(matches!(
            p.file_action(&jump, Command::LocateChange),
            Outcome::Located
        ));
        assert!(p.navigation.selected(9) && p.expanded.contains(&9));
        assert!(p.files.is_none() && p.file_reviews.is_empty());
        assert_eq!(Pick::body(&p.file_picks, false), "- src/main.rs:7");
        let _ = p.open_files(&p.navigation.scope.clone());
        assert!(matches!(
            p.file_action(&jump, Command::ToggleReviewed),
            Outcome::Ignore
        ));
        batch(&mut p, Batch::Show(Scope::Picked));
        assert!(matches!(
            p.file_action(&token(&p, 0), Command::Locate),
            Outcome::Located
        ));
        assert!(p.navigation.selected(99));
    }

    #[test]
    fn pending_review_tracks_paths_across_turns_and_retires_stale_batches() {
        let mut s = fixture();
        s.entries.push(entry(12, "user", "Next question"));
        let mut p = files_open(&s);
        batch(&mut p, Batch::Show(Scope::TurnChanges));
        assert!(visible_paths(&p).is_empty());
        batch(&mut p, Batch::Show(Scope::Pending));
        assert_eq!(visible_paths(&p), ["src/main.rs", "src/lib.rs"]);
        let old_batch = p.files.as_ref().unwrap().batch.clone();
        let main = token(&p, 0);
        assert!(matches!(
            p.file_action(&main, Command::ToggleReviewed),
            Outcome::Selected
        ));
        assert_eq!(visible_paths(&p), ["src/lib.rs"]);
        let _ = p.file_batch(&old_batch, Batch::AddVisible);
        assert!(p.file_picks.is_empty());
        assert!(matches!(
            p.file_action(&main, Command::ToggleReviewed),
            Outcome::Ignore
        ));
        batch(&mut p, Batch::AddVisible);
        assert_eq!(Pick::body(&p.file_picks, false), "- src/lib.rs");

        let old = token(&p, 2);
        p.files.as_mut().unwrap().set_query("main".into());
        assert!(visible_paths(&p).is_empty());
        p.files.as_mut().unwrap().set_query(String::new());
        assert!(matches!(
            p.file_action(&old, Command::LocateChange),
            Outcome::Ignore
        ));
        batch(&mut p, Batch::Clear);
        p.files = None;
        let mut prose = entry(13, "assistant", "See the implementation");
        prose.paths.push("src/main.rs:81".into());
        s.entries.push(prose);
        p.apply_snapshot(Arc::new(s));
        let _ = p.open_files(&p.navigation.scope.clone());
        batch(&mut p, Batch::Show(Scope::Pending));
        assert_eq!(visible_paths(&p), ["src/lib.rs"]);
        batch(&mut p, Batch::Show(Scope::Changes));
        assert!(matches!(
            p.file_action(&token(&p, 0), Command::ToggleReviewed),
            Outcome::Selected
        ));
        assert!(p.file_reviews.is_empty() && p.draft.is_empty() && p.pending.is_none());
    }

    #[test]
    fn reviews_expire_on_diff_status_replacement_eviction_and_scope_switch() {
        let mut s = fixture();
        let mut p = files_open(&s);
        let mark = |p: &mut Panel| {
            assert!(matches!(
                p.file_action(&token(p, 0), Command::ToggleReviewed),
                Outcome::Selected
            ));
            assert!(p.file_reviews.contains_key("src/main.rs"));
        };
        mark(&mut p);
        let old = token(&p, 0);
        s.entries[1].details = "+ update".into();
        p.apply_snapshot(Arc::new(s.clone()));
        assert!(p.file_reviews.is_empty());
        assert!(matches!(
            p.file_action(&old, Command::ToggleReviewed),
            Outcome::Ignore
        ));
        mark(&mut p);
        p.files = None;
        s.entries[1].status = "failed".into();
        p.apply_snapshot(Arc::new(s.clone()));
        assert!(p.file_reviews.is_empty());
        let _ = p.open_files(&p.navigation.scope.clone());
        mark(&mut p);
        assert!(matches!(
            p.file_action(&token(&p, 2), Command::ToggleReviewed),
            Outcome::Selected
        ));
        let mut newer = s.entries[1].clone();
        newer.id = 1;
        newer.paths = vec!["src/main.rs".into()];
        s.entries.push(newer);
        p.apply_snapshot(Arc::new(s.clone()));
        assert_eq!(p.file_reviews.len(), 1);
        assert!(p.file_reviews.contains_key("src/lib.rs"));
        mark(&mut p);
        s.entries.pop();
        p.apply_snapshot(Arc::new(s.clone()));
        assert!(!p.file_reviews.contains_key("src/main.rs"));
        for (root, thread) in [("/project", "two"), ("/other", "two")] {
            mark(&mut p);
            s.root = root.into();
            s.thread_id = Some(thread.into());
            p.apply_snapshot(Arc::new(s.clone()));
            assert!(p.file_reviews.is_empty() && p.files.is_none());
            let _ = p.open_files(&p.navigation.scope.clone());
        }
    }

    #[test]
    fn picks_keep_exact_mentions_in_selection_order_through_filters_streams_and_reopening() {
        let mut s = fixture();
        let mut p = files_open(&s);
        p.draft.active.input = text_editor::Content::with_text("草稿");
        use jterm_core::codex_ide::{Attachment, PastedImage};
        let image = PastedImage::from_data_url("data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap();
        Attachment::paste_into(&mut p.draft.active.images, image.clone()).unwrap();
        let owner = p.owner.clone();
        let first = token(&p, 1);
        assert!(matches!(
            p.file_action(&first, Command::Toggle),
            Outcome::Selected
        ));
        assert!(matches!(
            p.file_action(&first, Command::Toggle),
            Outcome::Ignore
        ));
        batch(&mut p, Batch::Show(Scope::Changes));
        batch(&mut p, Batch::AddVisible);
        batch(&mut p, Batch::AddVisible);
        assert_eq!(
            Pick::body(&p.file_picks, false),
            "- docs/说明.md\n- src/main.rs:22:3\n- src/lib.rs"
        );
        assert!(matches!(
            p.file_action(&token(&p, 0), Command::Select(1)),
            Outcome::Selected
        ));
        let mut newer = entry(12, "assistant", "another");
        newer.paths.push("src/main.rs:78:1".into());
        s.entries.push(newer);
        p.apply_snapshot(Arc::new(s));
        p.files.as_mut().unwrap().set_query("lib".into());
        let live = token(&p, 0);
        batch(&mut p, Batch::Show(Scope::Picked));
        assert!(matches!(
            p.file_action(&live, Command::Preview),
            Outcome::Ignore
        ));
        let files = p.files.as_ref().unwrap();
        assert_eq!(
            files
                .visible(&p.file_picks, &p.file_reviews, &p.file_notes)
                .iter()
                .map(|r| r.path.as_str())
                .collect::<Vec<_>>(),
            ["docs/说明.md", "src/main.rs", "src/lib.rs"]
        );
        assert!(matches!(p.file_action(&token(&p, 0), Command::Preview),
            Outcome::Preview(_, raw) if raw == "/project/src/main.rs:22:3"));
        assert!(matches!(
            p.file_action(&token(&p, 0), Command::Locate),
            Outcome::Located
        ));
        assert!(p.navigation.selected(3));
        let _ = p.open_files(&p.navigation.scope.clone());
        batch(
            &mut p,
            Batch::Append {
                owner: owner.clone(),
                review: true,
            },
        );
        assert_eq!(
            p.draft.active.input.text(),
            format!("草稿\n\n{REVIEW}\n\n- docs/说明.md\n- src/main.rs:22:3\n- src/lib.rs")
        );
        assert!(p.files.is_none() && p.file_picks.is_empty() && p.pending.is_none());
        assert!(p.draft.active.images == [Attachment::Pasted(image)]);
        assert_ne!(p.owner, owner);
    }

    #[test]
    fn picks_reject_stale_batches_prune_changed_or_evicted_sources_and_reset_on_switch() {
        let mut s = fixture();
        let mut p = files_open(&s);
        let old = p.files.as_ref().unwrap().batch.clone();
        p.files.as_mut().unwrap().set_query("main".into());
        let _ = p.file_batch(&old, Batch::AddVisible);
        assert!(p.file_picks.is_empty());
        batch(&mut p, Batch::AddVisible);
        assert_eq!(p.file_picks.len(), 1);
        let old = p.files.as_ref().unwrap().batch.clone();
        // Same path and message, replaced location. Never fall back to the other occurrence.
        s.entries[2].paths[1] = "src/main.rs:25".into();
        p.apply_snapshot(Arc::new(s.clone()));
        assert!(p.file_picks.is_empty());
        batch(&mut p, Batch::AddVisible);
        let _ = p.file_batch(
            &old,
            Batch::Append {
                owner: p.owner.clone(),
                review: false,
            },
        );
        assert!(p.draft.is_empty());
        p.files = None;
        s.entries[2].paths.clear();
        p.apply_snapshot(Arc::new(s.clone()));
        assert!(p.file_picks.is_empty());
        for (root, thread) in [("/project", "two"), ("/other", "two")] {
            let _ = p.open_files(&p.navigation.scope.clone());
            batch(&mut p, Batch::AddVisible);
            assert!(!p.file_picks.is_empty());
            s.root = root.into();
            s.thread_id = Some(thread.into());
            p.apply_snapshot(Arc::new(s.clone()));
            assert!(p.file_picks.is_empty() && p.files.is_none());
        }
    }

    #[test]
    fn timeline_press_survives_streaming_diffs_but_not_new_locations() {
        let mut s = fixture();
        let mut p = files_open(&s);
        let _ = p.file_action(&token(&p, 0), Command::ToggleReviewed);
        assert_eq!(p.file_reviews.len(), 1);
        batch(&mut p, Batch::Show(Scope::Timeline));
        let pressed = p.files.as_ref().unwrap().batch.clone();
        s.entries[1].details.push_str("+new line");
        p.apply_snapshot(Arc::new(s.clone()));
        assert!(p.file_reviews.is_empty());
        assert_eq!(p.files.as_ref().unwrap().batch, pressed);

        s.entries[1].id = 19;
        p.apply_snapshot(Arc::new(s.clone()));
        let after = p.files.as_ref().unwrap().batch.clone();
        assert_ne!(after, pressed);
        s.entries[1].paths.push("src/new.rs".into());
        p.apply_snapshot(Arc::new(s));
        assert_ne!(p.files.as_ref().unwrap().batch, after);
        let command = Batch::ReviewQuestion {
            question: 7,
            owner: p.owner.clone(),
            matches_only: false,
        };
        let _ = p.file_batch(&after, command);
        assert!(p.draft.active.input.text().is_empty());
    }

    #[test]
    fn review_question_appends_the_whole_group_without_touching_existing_work() {
        let mut s = fixture();
        s.entries[0].text = "private prompt".into();
        let mut p = files_open(&s);
        p.draft.active.input = text_editor::Content::with_text("保留");
        batch(&mut p, Batch::AddVisible);
        let picks = Pick::body(&p.file_picks, false);
        batch(&mut p, Batch::Show(Scope::Timeline));
        let command = |p: &Panel| Batch::ReviewQuestion {
            question: 7,
            owner: p.owner.clone(),
            matches_only: false,
        };
        let stale = p.files.as_ref().unwrap().batch.clone();
        p.files.as_mut().unwrap().set_query("main".into());
        let _ = p.file_batch(&stale, command(&p));
        batch(
            &mut p,
            Batch::ReviewQuestion {
                question: 7,
                owner: Id::unique(),
                matches_only: false,
            },
        );
        assert_eq!(p.draft.active.input.text(), "保留");
        let append = command(&p);
        batch(&mut p, append);
        let draft = p.draft.active.input.text();
        assert!(draft.starts_with("保留\n\n第 1 问 · 2 个变更文件"));
        assert!(draft.contains("`src/lib.rs`") && draft.contains("`src/main.rs`"));
        assert!(!draft.contains("private prompt") && !draft.contains("outside"));
        assert_eq!(Pick::body(&p.file_picks, false), picks);
        assert!(p.pending.is_none() && p.files.is_none() && p.file_reviews.is_empty());
        let _ = p.open_files(&p.navigation.scope.clone());
        batch(&mut p, Batch::Show(Scope::Timeline));
        let again = command(&p);
        batch(&mut p, again);
        assert_eq!(p.draft.active.input.text(), draft);
        assert!(p.error.as_deref().unwrap().contains("已有"));
        let full = sized_draft(MAX_PROMPT_BYTES);
        p.draft.active.input = text_editor::Content::with_text(&full);
        let append = command(&p);
        batch(&mut p, append);
        assert!(p.error.as_deref().unwrap().contains("128 KiB"));
        assert_eq!(p.draft.active.input.text(), full);
    }

    #[test]
    fn review_matches_only_appends_files_from_the_current_filter() {
        let mut p = files_open(&fixture());
        batch(&mut p, Batch::Show(Scope::Timeline));
        let command = Batch::ReviewQuestion {
            question: 7,
            owner: p.owner.clone(),
            matches_only: true,
        };
        let files = p.files.as_mut().unwrap();
        files.set_query("#1 main".into());
        let stale = files.batch.clone();
        files.set_query("#1 lib".into());
        let _ = p.file_batch(&stale, command.clone());
        assert!(p.draft.is_empty());
        batch(&mut p, command);
        assert_eq!(
            p.draft.active.input.text(),
            format!("第 1 问 · 1 个变更文件\n\n{REVIEW}\n\n- `src/lib.rs`")
        );
        assert!(p.pending.is_none() && p.files.is_none());
    }

    #[test]
    fn timeline_preserves_picks_filters_and_current_review_across_historical_jumps() {
        let mut s = fixture();
        let mut first = s.entries[1].clone();
        first.id = 101;
        let mut second = first.clone();
        second.id = 102;
        second.paths = vec!["src/main.rs:4".into()];
        s.entries
            .splice(0..0, [entry(100, "user", "EARLY Fix"), first, second]);
        let mut p = files_open(&s);
        p.draft.active.input = text_editor::Content::with_text("保留");
        p.files.as_mut().unwrap().set_query("main".into());
        batch(&mut p, Batch::AddVisible);
        let _ = p.file_action(&token(&p, 0), Command::ToggleReviewed);
        assert!(p.files.as_ref().unwrap().timeline.filter("").is_empty());
        batch(&mut p, Batch::Show(Scope::Timeline));
        let files = p.files.as_mut().unwrap();
        assert_eq!(files.query, "");
        files.set_query("early".into());
        let groups = files.timeline.filter(&files.query);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files, [("src/main.rs", 102), ("src/lib.rs", 101)]);
        let locate = || {
            Batch::LocateTimeline(TimelineTarget {
                question: 100,
                path: Some("src/main.rs".into()),
                entry: 102,
            })
        };
        let previous = files.batch.clone();
        batch(&mut p, locate());
        assert!(p.navigation.selected(102) && p.expanded.contains(&102));
        batch(&mut p, Batch::MarkAndAdvance);
        batch(&mut p, Batch::Annotate("src/main.rs".into()));
        assert!(!p.files.as_ref().unwrap().editing());
        let Action::FileBatch(id, Batch::EndReview) = p.escape_action() else {
            panic!("Esc should return to the filtered timeline");
        };
        let _ = p.file_batch(&id, Batch::EndReview);
        let _ = p.file_batch(&previous, locate());
        assert!(!p.files.as_ref().unwrap().reviewing());
        assert_eq!(p.files.as_ref().unwrap().query, "early");
        batch(&mut p, Batch::Show(Scope::All));
        assert_eq!(p.files.as_ref().unwrap().query, "main");
        batch(&mut p, Batch::Show(Scope::Timeline));
        let stale = p.files.as_ref().unwrap().batch.clone();
        s.entries[0].text = "renamed".into();
        p.apply_snapshot(Arc::new(s.clone()));
        let _ = p.file_batch(&stale, locate());
        batch(&mut p, locate());
        assert!(!p.files.as_ref().unwrap().reviewing());
        p.files.as_mut().unwrap().set_query("renamed".into());
        batch(&mut p, locate());
        assert!(p.files.as_ref().unwrap().reviewing());
        s.entries.remove(2);
        p.apply_snapshot(Arc::new(s.clone()));
        assert!(!p.files.as_ref().unwrap().reviewing());
        assert_eq!(p.file_reviews.len(), 1);
        assert_eq!(p.file_reviews["src/main.rs"].entry, 9);
        assert_eq!(Pick::body(&p.file_picks, false), "- src/main.rs:22:3");
        assert_eq!(p.draft.active.input.text(), "保留");
        let old = p.files.as_ref().unwrap().batch.clone();
        s.thread_id = Some("other".into());
        p.apply_snapshot(Arc::new(s));
        let _ = p.file_batch(&old, locate());
        assert!(p.files.is_none() && p.navigation.anchor.is_none());
    }

    #[test]
    fn timeline_pages_keep_clicks_on_visible_targets_and_reset_on_search() {
        let mut state = fixture();
        for n in 0..25 {
            let mut item = state.entries[1].clone();
            item.id = 50 + n;
            item.paths = vec![format!("file-{n}.rs")];
            state.entries.push(item);
        }
        let mut p = files_open(&state);
        batch(&mut p, Batch::Show(Scope::Timeline));
        // A new path moves the final item on page one onto page two.
        batch(
            &mut p,
            Batch::LocateTimeline(TimelineTarget {
                question: 7,
                entry: 51,
                path: Some("file-1.rs".into()),
            }),
        );
        let mut shifted = state.clone();
        let mut item = state.entries[1].clone();
        item.id = 75;
        item.paths = vec!["new.rs".into()];
        shifted.entries.push(item);
        p.apply_snapshot(Arc::new(shifted));
        assert!(p.files.as_ref().unwrap().reviewing() && p.navigation.selected(51));
        assert_eq!(p.files.as_ref().unwrap().timeline_page, 1);
        p.apply_snapshot(Arc::new(state));
        batch(&mut p, Batch::EndReview);
        assert_eq!(p.files.as_ref().unwrap().timeline_page, 0);
        let first = p.files.as_ref().unwrap().batch.clone();
        let locate = || {
            Batch::LocateTimeline(TimelineTarget {
                question: 7,
                entry: 74,
                path: Some("file-24.rs".into()),
            })
        };
        batch(&mut p, Batch::TimelinePage(1));
        let _ = p.file_batch(&first, locate());
        batch(&mut p, locate());
        assert!(!p.files.as_ref().unwrap().reviewing());
        batch(
            &mut p,
            Batch::LocateTimeline(TimelineTarget {
                question: 7,
                entry: 7,
                path: None,
            }),
        );
        assert!(p.navigation.selected(7));
        batch(&mut p, Batch::EndReview);
        let files = p.files.as_mut().unwrap();
        assert_eq!(files.timeline_page, 1);
        files.set_query("file-24".into());
        assert_eq!(files.timeline_page, 0);
        batch(&mut p, locate());
        assert!(p.navigation.selected(74) && p.expanded.contains(&74));
    }

    #[test]
    fn compact_timeline_click_opens_a_single_historical_activity() {
        use iced::advanced::{layout, widget::Tree, Layout, Shell};
        use iced::{mouse, Event, Rectangle, Size};

        let mut p = files_open(&fixture());
        batch(&mut p, Batch::Show(Scope::Timeline));
        let renderer = iced::Renderer::Secondary(crate::test_renderer::software_renderer());
        let mut view = p.files.as_ref().unwrap().view(&p, true);
        let mut tree = Tree::new(view.as_widget());
        let bounds = Rectangle::with_size(Size::new(320.0, 430.0));
        let node = view.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, bounds.size()),
        );
        let layout = Layout::new(&node);
        let list = layout.children().last().unwrap().children().next().unwrap();
        let card = list.children().next().unwrap().children().next().unwrap();
        let target = card
            .children()
            .nth(2)
            .unwrap()
            .children()
            .last()
            .unwrap()
            .bounds();
        assert!(bounds.contains(target.center()));
        let mut messages = Vec::new();
        for event in [
            mouse::Event::ButtonPressed(mouse::Button::Left),
            mouse::Event::ButtonReleased(mouse::Button::Left),
        ] {
            view.as_widget_mut().update(
                &mut tree,
                &Event::Mouse(event),
                layout,
                mouse::Cursor::Available(target.center()),
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut Shell::new(&mut messages),
                &bounds,
            );
        }
        assert!(
            matches!(&messages[..], [Message::Codex(Action::FileBatch(_, Batch::LocateTimeline(target)))]
            if target.entry == 9 && target.question == 7 && target.path.as_deref() == Some("src/main.rs"))
        );
    }

    #[test]
    fn turn_changes_follow_loaded_questions_and_keep_older_mentions_and_picks() {
        let mut s = fixture();
        s.entries.remove(0);
        let mut p = files_open(&s);
        batch(&mut p, Batch::Show(Scope::TurnChanges));
        let paths = |p: &Panel| {
            p.files
                .as_ref()
                .unwrap()
                .matches(&p.file_reviews, &p.file_notes)
                .map(|r| r.path.clone())
                .collect::<Vec<_>>()
        };
        assert!(paths(&p).is_empty()); // The pending prompt doesn't count.
        s.entries.insert(0, entry(99, "user", "older question"));
        p.apply_snapshot(Arc::new(s.clone()));
        assert_eq!(paths(&p), ["src/main.rs", "src/lib.rs"]);
        assert!(matches!(
            p.file_action(&token(&p, 0), Command::Toggle),
            Outcome::Selected
        ));
        let old_batch = p.files.as_ref().unwrap().batch.clone();
        let old_row = token(&p, 2);
        // No paths have changed. The new confirmed question alone resets the list.
        s.entries.insert(3, entry(1, "user", "new question"));
        p.apply_snapshot(Arc::new(s.clone()));
        assert!(paths(&p).is_empty());
        let _ = p.file_batch(&old_batch, Batch::Clear);
        assert_eq!(p.file_picks.len(), 1);
        assert!(matches!(
            p.file_action(&old_row, Command::Toggle),
            Outcome::Ignore
        ));
        assert!(matches!(
            p.file_action(&token(&p, 2), Command::Toggle),
            Outcome::Ignore
        ));

        let mut current = entry(2, "activity", "change");
        current.item_type = "fileChange".into();
        current.paths = vec!["src/main.rs:81".into()];
        s.entries.push(current);
        let mut reply = entry(8, "assistant", "mention");
        reply.paths = vec!["src/lib.rs".into()];
        s.entries.push(reply);
        p.apply_snapshot(Arc::new(s));
        assert_eq!(paths(&p), ["src/main.rs"]);
        // The filter selects paths only. Navigation and the frozen location
        // still span the older turn, even when its message IDs are higher.
        let current = p
            .files
            .as_ref()
            .unwrap()
            .matches(&p.file_reviews, &p.file_notes)
            .next()
            .unwrap()
            .token
            .clone();
        assert!(matches!(
            p.file_action(&current, Command::Select(1)),
            Outcome::Selected
        ));
        assert_eq!(
            p.files
                .as_ref()
                .unwrap()
                .matches(&p.file_reviews, &p.file_notes)
                .next()
                .unwrap()
                .current()
                .entry,
            3
        );
        assert_eq!(Pick::body(&p.file_picks, false), "- src/main.rs:22:3");
        batch(&mut p, Batch::Show(Scope::Changes));
        assert_eq!(paths(&p), ["src/lib.rs", "src/main.rs"]);
    }

    #[test]
    fn batches_cap_additions_and_append_atomically_by_utf8_bytes() {
        let mut s = fixture();
        for n in 0..40 {
            let mut e = entry(100 + n, "assistant", "file");
            e.paths.push(format!("项目/{n}.rs:2"));
            s.entries.push(e);
        }
        let mut p = files_open(&s);
        batch(&mut p, Batch::AddVisible);
        assert_eq!(p.file_picks.len(), MAX_PICKS);
        assert_eq!(p.file_picks[31].path, "项目/8.rs");
        assert!(matches!(
            p.file_action(&token(&p, 32), Command::Toggle),
            Outcome::Ignore
        ));
        batch(&mut p, Batch::Clear);
        assert!(p.file_picks.is_empty());
        p.files.as_mut().unwrap().set_query("项目/7.".into());
        batch(&mut p, Batch::AddVisible);
        let addition = "\n\n- 项目/7.rs:2";
        let prefix = sized_draft(MAX_PROMPT_BYTES - addition.len());
        batch(
            &mut p,
            Batch::Append {
                owner: Id::unique(),
                review: false,
            },
        );
        assert!(p.draft.is_empty());
        let append = Batch::Append {
            owner: p.owner.clone(),
            review: false,
        };
        p.draft.active.input = text_editor::Content::with_text(&format!("{prefix}x"));
        batch(&mut p, append.clone());
        assert_eq!(p.draft.active.input.text(), format!("{prefix}x"));
        assert_eq!(p.file_picks.len(), 1);
        assert!(p.error.as_deref().unwrap().contains("128 KiB"));
        p.draft.active.input = text_editor::Content::with_text(&prefix);
        batch(&mut p, append);
        assert_eq!(p.draft.active.input.text(), format!("{prefix}{addition}"));
        assert!(p.file_picks.is_empty() && p.pending.is_none());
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
        let reviews = Reviews::new();
        let mut state = fixture();
        let mut index = Index::new(&state);
        assert_eq!(
            index
                .matches(&reviews, &[])
                .map(|r| (r.path.as_str(), r.current().entry, r.change.is_some()))
                .collect::<Vec<_>>(),
            [
                ("src/main.rs", 3, true),
                ("docs/说明.md", 3, false),
                ("src/lib.rs", 9, true)
            ]
        );
        index.query = " MAIN ".into();
        assert_eq!(index.matches(&reviews, &[]).count(), 1);
        assert_eq!(
            index.matches(&reviews, &[]).next().unwrap().current().raw,
            "/project/src/main.rs:22:3"
        );
        let mut plain = entry(10, "assistant", "a newer mention without a line");
        plain.paths.push("src/main.rs".into());
        state.entries.push(plain);
        index.rebuild(&state);
        let file = index.matches(&reviews, &[]).next().unwrap();
        assert_eq!(file.current().entry, 10);
        assert_eq!(file.current().raw, "src/main.rs");
        assert_eq!(file.mentions[1].raw, "/project/src/main.rs:22:3");
        state.entries[1].item_type = "activityGroup".into();
        index.rebuild(&state);
        assert!(index
            .matches(&reviews, &[])
            .next()
            .unwrap()
            .change
            .is_none());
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
        assert!(index.items[0].change.is_some());
    }

    #[test]
    fn selected_mention_survives_filtering_streaming_and_older_history() {
        let mut p = Panel::new("/project".into());
        let mut s = fixture();
        s.entries[1].paths.extend([
            "/project/src/main.rs:5:3".into(),
            "src/main.rs:17:8".into(),
            "src/main.rs".into(),
        ]);
        p.apply_snapshot(Arc::new(s.clone()));
        p.draft.active.input = text_editor::Content::with_text("keep");
        let scope = p.navigation.scope.clone();
        let _ = p.open_files(&scope);
        let token = p.files.as_ref().unwrap().items[0].token.clone();
        assert_eq!(p.files.as_ref().unwrap().items[0].mentions.len(), 2);
        assert!(matches!(
            p.file_action(&token, Command::Select(2)),
            Outcome::Ignore
        ));
        assert!(matches!(
            p.file_action(&token, Command::Select(1)),
            Outcome::Selected
        ));
        // A delayed click from the previous selection must not jump or read.
        for command in [Command::Preview, Command::Locate, Command::Select(0)] {
            assert!(matches!(p.file_action(&token, command), Outcome::Ignore));
        }
        let token = p.files.as_ref().unwrap().items[0].token.clone();
        p.files.as_mut().unwrap().query = "lib".into();
        assert!(matches!(
            p.file_action(&token, Command::Select(0)),
            Outcome::Ignore
        ));

        let mut older = entry(90, "user", "older");
        older.paths = vec!["src/main.rs:4".into()];
        s.entries.insert(0, older);
        let mut newer = entry(8, "assistant", "newer");
        newer.paths = vec!["src/main.rs:55:9".into(), "README.md".into()];
        s.entries.push(newer);
        p.apply_snapshot(Arc::new(s));
        let files = p.files.as_mut().unwrap();
        files.query = "MAIN".into();
        let file = files
            .matches(&p.file_reviews, &p.file_notes)
            .next()
            .unwrap();
        assert_eq!(file.mentions.len(), 4);
        assert_eq!(file.selected, Some(2));
        let token = file.token.clone();
        assert!(matches!(
            p.file_action(&token, Command::Preview),
            Outcome::Preview(_, raw) if raw == "src/main.rs:17:8"
        ));
        assert!(matches!(
            p.file_action(&token, Command::Locate),
            Outcome::Located
        ));
        assert!(p.files.is_none() && p.navigation.selected(9) && p.expanded.contains(&9));
        assert_eq!(p.draft.active.input.text(), "keep");
        assert!(p.pending.is_none());
    }

    #[test]
    fn stepping_forward_uses_that_messages_own_location_and_inserts_only_the_path() {
        let mut p = Panel::new("/project".into());
        let mut s = fixture();
        p.apply_snapshot(Arc::new(s.clone()));
        let _ = p.open_files(&p.navigation.scope.clone());
        let token = |p: &Panel| p.files.as_ref().unwrap().items[0].token.clone();
        assert!(matches!(
            p.file_action(&token(&p), Command::Select(1)),
            Outcome::Selected
        ));
        assert!(matches!(p.file_action(&token(&p), Command::Preview),
            Outcome::Preview(_, raw) if raw == "./src/main.rs"));
        assert!(matches!(
            p.file_action(&token(&p), Command::Select(0)),
            Outcome::Selected
        ));
        let mut newer = entry(6, "assistant", "new");
        newer.paths = vec!["src/main.rs:77".into()];
        s.entries.push(newer);
        p.apply_snapshot(Arc::new(s.clone()));
        assert!(matches!(p.file_action(&token(&p), Command::Preview),
            Outcome::Preview(_, raw) if raw == "/project/src/main.rs:22:3"));

        // The selected message leaves the bounded transcript.
        s.entries.retain(|item| item.id != 3);
        p.apply_snapshot(Arc::new(s));
        assert!(matches!(p.file_action(&token(&p), Command::Preview),
            Outcome::Preview(_, raw) if raw == "src/main.rs:77"));
        let owner = p.owner.clone();
        assert!(matches!(
            p.file_action(&token(&p), Command::Insert(owner)),
            Outcome::FocusDraft
        ));
        assert_eq!(p.draft.active.input.text(), "src/main.rs");
        assert!(p.pending.is_none());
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
        batch(&mut p, Batch::AddVisible);
        batch(
            &mut p,
            Batch::Append {
                owner: owner.clone(),
                review: true,
            },
        );
        assert_eq!(p.draft.active.input.text(), "follow up");
        assert_eq!(p.file_picks.len(), 3);
        batch(&mut p, Batch::Clear);
        assert_eq!(p.state.approval.as_ref().unwrap().token, 1);
        state.approval = None;
        p.apply_snapshot(Arc::new(state.clone()));
        assert!(matches!(
            p.file_action(&token, insert.clone()),
            Outcome::Ignore
        ));
        let token = p.files.as_ref().unwrap().items[0].token.clone();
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
        p.draft.active.input = text_editor::Content::with_text(&sized_draft(MAX_PROMPT_BYTES));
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
