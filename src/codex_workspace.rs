//! Two distinct sources share one disclosure layout. A CLI projection only
//! observes the owning terminal. A project IDE opens a private App Server.
mod files;
mod focus;
mod steering;
mod turn_find;
mod unconfirmed;
use turn_find::Turn;

use crate::preview_syntax::{
    parse_markdown_blocks, parse_markdown_inlines, tokenize_line_stateful, Language, LineLexState,
    MdBlock, MdInline,
};
use crate::{Frost, Message, Session, TerminalState};
use iced::advanced::widget::{tree, Tree};
use iced::advanced::{layout, mouse, overlay, renderer, Clipboard, Layout, Shell, Widget};
use iced::widget::{
    button, column, container, opaque, pick_list, rich_text, row, scrollable, span, stack, text,
    text_editor, text_input, Space,
};
use iced::widget::{operation, Id};
use iced::{keyboard, Alignment, Color, Element, Length, Task};
use iced::{Event, Rectangle, Size};
use jterm_core::codex_conversation::{self as conversation, Conversation, Item};
use jterm_core::codex_ide::{
    Approval, Attachment, Client, Entry, PastedImage, Permission, Snapshot, Thread,
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    path::Path,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

const NATIVE_ROWS: usize = 7;
const SEARCH_INPUT: Id = Id::new("codex-conversation-search");
const MATCH_VIEW: Id = Id::new("codex-conversation-match");
const QUESTION_VIEW: Id = Id::new("codex-conversation-questions");
const PROJECT_INPUT: Id = Id::new("codex-project-root");
const IMAGE_INPUT: Id = Id::new("codex-image-path");
const MAX_IMAGES: usize = 8;
// Matches the byte limit enforced by Client::send_with_images.
const MAX_PROMPT_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone)]
pub(crate) enum Action {
    Open,
    Close,
    CancelClose,
    DiscardAndClose(Id),
    History,
    HistoryFilter(String),
    Find,
    FindText(Id, String),
    FindScope(Id, FindScope),
    FindReveal(Option<Id>),
    FindStep(bool),
    FindClose,
    Questions(Id),
    Files(Id),
    FilesFilter(Id, String),
    FilesClose(Id),
    FileEntry(Id, files::Command),
    FileBatch(Id, files::Batch),
    FileNote(Id, files::NoteAction),
    Progress(Id),
    Read(Id, Option<Anchor>),
    Tick,
    Root(String),
    Connect,
    Reconnect,
    Disconnect,
    Edit(Id, text_editor::Action),
    DraftSelection { owner: Id, turn: Id, cut: bool },
    AddToDraft(Id, u64, String),
    QuoteCode(Id, u64, usize, String),
    ImagePicker(Id),
    ImagePath(Id, String),
    Attach(Id),
    RemoveImage(Id, usize),
    PasteStart(Id, Id),
    PasteFallback(Id, Id),
    ClipboardImage(Id, Id, Result<Option<PastedImage>, String>),
    ChoosePermission(Id, u64, Permission),
    ConfirmFull(Id, u64, bool),
    Send(Id, Id),
    Steer(steering::Request),
    SubmitShortcut(Option<(Id, Id)>),
    Recover(Id),
    Stop(Id),
    New,
    Refresh,
    Older,
    Archive(String),
    CycleModel,
    CycleEffort,
    Resume(String),
    RetryHistory(Id, u64),
    Decide(u64, bool),
    Copy(String),
    Expand(u64),
    Preview(Id, u64, String),
    Raw(usize, Option<u64>),
    ReadCli(usize, Option<u64>, Option<f32>),
    Fold(usize, Option<u64>, u64),
    File(usize, Option<u64>, String),
}

// The reader projects only the rows above the native input area. History
// is immutable within its revision; compare the live part byte-for-byte, as
// corrections can replace a row without changing its length or identity.
#[derive(PartialEq, Eq)]
struct ReaderBody {
    start: usize,
    end: usize,
    history_len: usize,
    history_revision: u64,
    live: String,
}

#[derive(Default)]
pub(crate) struct Reader {
    direct: bool,
    scope: Option<Option<u64>>,
    raw: bool,
    model: Conversation,
    body: Option<ReaderBody>,
    // A bounded CLI projection has no message IDs. Pin one snapshot so
    // rotation of the 240-row input window cannot move text under the reader.
    reading: Option<(f32, Conversation)>,
    expanded: HashSet<u64>,
    last: Option<Instant>,
    pub(crate) dirty: bool,
}

impl Reader {
    pub(crate) fn new(direct: bool) -> Self {
        Self {
            direct,
            ..Default::default()
        }
    }

    fn shown(&self) -> &Conversation {
        self.reading
            .as_ref()
            .map_or(&self.model, |(_, model)| model)
    }

    fn pane_ready(&self, t: &TerminalState, width: f32, cursor: usize) -> bool {
        self.scope.is_some()
            && !self.shown().items.is_empty()
            && !self.model.blocked
            && width >= 240.0
            && t.vt.screen.grid.rows() > NATIVE_ROWS + 5
            && (!t.is_cursor_visible() || cursor >= NATIVE_ROWS)
            && t.inline_cli_scope_floor().is_some()
    }

    fn first_native_row(t: &TerminalState) -> usize {
        let last = t.vt.screen.grid.rows().saturating_sub(NATIVE_ROWS);
        if t.is_cursor_visible() {
            // A short conversation can leave the prompt well above the footer.
            last.min(t.get_cursor_pos().0.saturating_sub(1))
        } else {
            last
        }
    }

    fn read(&mut self, offset: Option<f32>) {
        if let Some(y) = offset {
            self.reading
                .get_or_insert_with(|| (y, self.model.clone()))
                .0 = y;
        } else if self.reading.take().is_some() {
            // The last projection retained expanded groups from the pinned
            // snapshot. Reconcile them with the live model on the next refresh.
            self.body = None;
        }
    }

    fn native_prompt(screen: &str) -> bool {
        let lines = screen.lines().map(str::to_owned).collect::<Vec<_>>();
        // Esc closes a picker but keeps the draft, including its / or @.
        // An open slash menu has a second marker on the selected command.
        let mut prompts = lines.iter().rev().filter_map(|line| {
            line.trim_start()
                .strip_prefix(['›', '❯'])
                .map(str::trim_start)
        });
        let slash_menu = prompts.next().is_some_and(|s| s.starts_with('/'))
            && prompts
                .next()
                .is_some_and(|s| s.starts_with('/') && s.contains("  "));
        if slash_menu
            || lines.iter().any(|line| {
                let line = line.trim_start();
                line.starts_with("reverse-i-search:")
                    || line.starts_with("forward-i-search:")
                    // The CLI elides the end of the hint on narrow screens.
                    || line.starts_with("enter select ·")
                    || line.starts_with("enter/tab insert")
            })
        {
            return true;
        }
        // The shared projection checks its final 18 lines. Long command
        // previews can put an approval near the top of a tall terminal.
        lines
            .chunks(18)
            .any(|part| conversation::project(part).blocked)
    }

    pub(crate) fn capture(&mut self, t: &TerminalState) {
        self.capture_with_clock(t, Instant::now);
    }

    fn capture_with_clock(&mut self, t: &TerminalState, clock: impl FnOnce() -> Instant) {
        let Some((floor, epoch)) = t.inline_text_scope() else {
            if self.scope.is_some() {
                *self = Self::new(self.direct)
            }
            return;
        };
        if self.scope != Some(epoch) {
            *self = Self::new(self.direct);
            if !self.direct
                && !t
                    .running_command_text()
                    .is_some_and(crate::immersive_command::codex_command)
            {
                return;
            }
            self.scope = Some(epoch);
        }
        let end = t.scrollback_len() + t.vt.screen.grid.rows();
        let split = t.scrollback_len() + Self::first_native_row(t);
        // Interactive overlays must win on the very first terminal refresh,
        // even while the user is reading history or projection is throttled.
        let start = floor.max(t.scrollback_len());
        let blocked = split <= floor || end.saturating_sub(start) > 256 || {
            let (screen, capped) = t.rows_text(start, end, 96 * 1024);
            capped || Self::native_prompt(&screen)
        };
        if blocked {
            self.body = None;
            self.model = Conversation {
                blocked: true,
                ..Conversation::default()
            };
            self.dirty = false;
            self.last = None;
            return;
        }
        let now = clock();
        let throttled = self
            .last
            .is_some_and(|last| now.duration_since(last) < Duration::from_millis(100));
        if throttled && self.dirty {
            return;
        }
        // A footer-only echo needs neither a new projection nor a 110 ms
        // reader tick. Check the full screen for interactive prompts first.
        let history = t.scroll_history();
        let from = floor.max(split.saturating_sub(240));
        let (live, capped) = t.rows_text(from.max(history.len), split, 96 * 1024);
        let source = ReaderBody {
            start: from,
            end: split,
            history_len: history.len,
            history_revision: history.revision,
            live,
        };
        if !capped && self.body.as_ref() == Some(&source) {
            self.dirty = false;
            return;
        }
        if throttled {
            self.dirty = true;
            return;
        }
        self.last = Some(now);
        self.dirty = false;
        let full;
        let (body, truncated) = if from < history.len {
            full = t.rows_text(from, split, 96 * 1024);
            (full.0.as_str(), full.1)
        } else {
            (source.live.as_str(), capped)
        };
        let model = if truncated {
            Conversation {
                blocked: true,
                ..Conversation::default()
            }
        } else {
            conversation::project_reader(&body.lines().map(str::to_owned).collect::<Vec<_>>())
        };
        self.body = (!truncated).then_some(source);
        let shown = self
            .reading
            .as_ref()
            .map_or(&model, |(_, snapshot)| snapshot);
        self.expanded.retain(|id| {
            shown
                .items
                .iter()
                .any(|v| matches!(v, Item::Activity { id: i, .. } if i == id))
        });
        self.model = model;
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FindScope {
    #[default]
    All,
    Questions,
    Replies,
    Activities,
    Changes,
}

impl FindScope {
    const OPTIONS: [Self; 5] = [
        Self::All,
        Self::Questions,
        Self::Replies,
        Self::Activities,
        Self::Changes,
    ];

    fn includes(self, e: &Entry) -> bool {
        match self {
            Self::All => true,
            Self::Questions => e.kind == "user" && e.id != 0,
            Self::Replies => e.kind == "assistant",
            Self::Activities => e.kind == "activity",
            Self::Changes => e.kind == "activity" && e.item_type == "fileChange",
        }
    }
}

impl std::fmt::Display for FindScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::All => "全部",
            Self::Questions => "提问",
            Self::Replies => "回复",
            Self::Activities => "操作",
            Self::Changes => "变更",
        })
    }
}

/// One hit per message, even if its title, details and filenames all match.
/// Item ids, unlike row numbers, survive prepending earlier turns.
#[derive(Default)]
struct ConversationSearch {
    scope: FindScope,
    query: String,
    pattern: Option<regex::Regex>,
    hits: Vec<u64>,
    selected: usize,
    collapsed: bool,
    reveal: Option<Id>,
}

impl ConversationSearch {
    fn set_query(&mut self, query: String, entries: &[Entry]) {
        let (turn, needle) = Turn::parse(&query);
        self.pattern = turn.pattern(needle);
        self.query = query;
        self.hits.clear();
        self.selected = 0;
        self.collapsed = false;
        self.reveal = None;
        self.refresh(entries);
    }

    fn set_scope(&mut self, scope: FindScope, entries: &[Entry]) {
        if self.scope != scope {
            self.scope = scope;
            self.refresh_with_fallback(entries, 0);
        }
    }

    fn current(&self) -> Option<u64> {
        self.hits.get(self.selected).copied()
    }

    fn refresh(&mut self, entries: &[Entry]) {
        self.refresh_with_fallback(entries, self.selected);
    }

    fn refresh_with_fallback(&mut self, entries: &[Entry], fallback: usize) {
        let Some(pattern) = &self.pattern else { return };
        let old = self.current();
        let (turn, _) = Turn::parse(&self.query);
        let bounds = turn.bounds(entries, |e| FindScope::Questions.includes(e));
        self.hits.clear();
        self.hits.extend(
            entries[bounds]
                .iter()
                .filter(|e| turn == Turn::All || e.id != 0)
                .filter(|e| self.scope.includes(e))
                .filter(|e| Self::fields(e).any(|field| pattern.is_match(field)))
                .map(|e| e.id),
        );
        self.selected = self
            .hits
            .iter()
            .position(|id| Some(*id) == old)
            .unwrap_or_else(|| fallback.min(self.hits.len().saturating_sub(1)));
        if self.current() != old {
            self.changed_selection();
        }
    }

    fn changed_selection(&mut self) {
        // A pressed button or queued key must not follow a replacement hit.
        // The provisional local echo has no durable reading position.
        self.reveal = self.current().filter(|id| *id != 0).map(|_| Id::unique());
        self.collapsed = false;
    }

    fn fields(entry: &Entry) -> impl Iterator<Item = &str> {
        [entry.text.as_str(), entry.details.as_str()]
            .into_iter()
            .chain(entry.paths.iter().map(String::as_str))
    }

    fn step(&mut self, previous: bool) {
        let count = self.hits.len();
        if count > 0 {
            self.selected = (self.selected + if previous { count - 1 } else { 1 }) % count;
            self.changed_selection();
        }
    }

    fn toolbar<'a>(
        &'a self,
        owner: &'a Id,
        entries: &[Entry],
        pane_width: f32,
        shortcuts: bool,
    ) -> Element<'a, Message> {
        let total = self.hits.len();
        let count = if self.query.trim().is_empty() {
            let available = entries.iter().filter(|e| self.scope.includes(e)).count();
            format!("{available} 条消息")
        } else if self.pattern.is_none() {
            "关键词过长".into()
        } else {
            let ordinal = if total > 0 { self.selected + 1 } else { 0 };
            if pane_width < 560.0 {
                format!("{ordinal}/{total}")
            } else {
                format!("{ordinal} / {total} 条匹配")
            }
        };
        let scope = pick_list(FindScope::OPTIONS, Some(self.scope), move |scope| {
            Message::Codex(Action::FindScope(owner.clone(), scope))
        })
        .text_size(13)
        .padding([6, 8]);
        let field = crate::find_focus::input(
            SEARCH_INPUT,
            &self.query,
            text_input("查找消息 · #3 或 #last 路径", &self.query)
                .size(14)
                .padding(7)
                .on_input(move |q| Message::Codex(Action::FindText(owner.clone(), q)))
                .on_submit(Message::Codex(Action::FindStep(false))),
            Some(Box::new(move |event| match event {
                keyboard::Event::KeyPressed {
                    key: keyboard::Key::Named(keyboard::key::Named::Enter),
                    modifiers,
                    ..
                } if *modifiers == keyboard::Modifiers::ALT => {
                    Some(Message::Codex(Action::FindReveal(self.reveal.clone())))
                }
                _ => None,
            })),
            shortcuts,
        );
        let step = |label, previous| {
            control(label, Action::FindStep(previous))
                .padding([6, 6])
                .on_press_maybe((total > 1).then_some(Message::Codex(Action::FindStep(previous))))
        };
        let compact = pane_width < 800.0;
        let reveal = crate::widget_identity_scope::scope_key(
            self.reveal.clone(),
            button(
                text(if compact {
                    "定位原文"
                } else {
                    "定位原文  Alt+Enter"
                })
                .size(13),
            )
            .padding([6, 6])
            .style(button::primary)
            .on_press_maybe(
                self.reveal
                    .clone()
                    .map(|token| Message::Codex(Action::FindReveal(Some(token)))),
            ),
        );
        let actions = row![
            text(count).size(13),
            step("上一条", true),
            step("下一条", false),
            reveal,
            control("清空", Action::FindText(owner.clone(), String::new())).padding([6, 6]),
            control("关闭", Action::FindClose).padding([6, 6]),
        ]
        .spacing(4)
        .align_y(Alignment::Center)
        .wrap();
        let bar = row![
            row![scope, field]
                .spacing(6)
                .width(Length::Fill)
                .align_y(Alignment::Center),
            actions,
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        if compact {
            bar.wrap().into()
        } else {
            bar.into()
        }
    }

    /// The matching line can be far down a long tool output or code block.
    fn excerpt<'a>(&self, entry: &Entry) -> Option<Element<'a, Message>> {
        let pattern = self.pattern.as_ref()?;
        let (body, found) =
            Self::fields(entry).find_map(|field| pattern.find(field).map(|m| (field, m)))?;
        let start = body[..found.start()]
            .char_indices()
            .rev()
            .nth(39)
            .map_or(0, |(i, _)| i);
        // Keep adjacent log lines and Markdown fences out of the match.
        let before = body[start..found.start()]
            .rsplit(['\n', '\r'])
            .next()
            .unwrap_or_default()
            .to_owned();
        let after: String = body[found.end()..]
            .chars()
            .take(64)
            .take_while(|c| *c != '\n' && *c != '\r')
            .collect();
        let spans = [
            span(before),
            span(found.as_str().to_owned())
                .background(Color::from_rgb8(253, 218, 104))
                .color(Color::from_rgb8(30, 41, 59)),
            span(after),
        ];
        Some(rich_text::<(), Message, _, _>(spans).size(14).into())
    }
}

/// The native scrollable has no notion of a message. Keep its top edge
/// relative to the actual laid-out message, including after reflow, history
/// prepends and removal of old records from the bounded server snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Anchor {
    id: u64,
    inset: f32,
}

struct Navigation {
    scope: Id,
    anchor: Option<Anchor>,
    unread: bool,
    directory: bool,
}

fn questions(entries: &[Entry]) -> impl DoubleEndedIterator<Item = &Entry> {
    // Server history can be prepended with higher ids. Keep document order
    // and exclude the provisional echo until the question is confirmed.
    entries.iter().filter(|e| FindScope::Questions.includes(e))
}

fn question_preview(body: &str) -> String {
    let preview = single_line_preview(body);
    if preview.is_empty() {
        "（无文字提问）".into()
    } else {
        preview
    }
}

fn single_line_preview(body: &str) -> String {
    let mut chars = body
        .split_whitespace()
        .flat_map(|word| word.chars().chain([' ']));
    let mut preview: String = chars.by_ref().take(64).collect();
    if preview.ends_with(' ') {
        preview.pop();
    }
    if chars.any(|c| c != ' ') {
        preview.push('…');
    }
    jterm_core::review_input::safe_inline_display(&preview, 256)
}

impl Navigation {
    fn new() -> Self {
        Self {
            scope: Id::unique(),
            anchor: None,
            unread: false,
            directory: false,
        }
    }

    fn selected(&self, id: u64) -> bool {
        self.anchor
            .is_some_and(|a| a.id == id && a.inset.abs() <= 0.5)
    }

    fn jump(&self, id: u64) -> Message {
        Message::Codex(Action::Read(
            self.scope.clone(),
            Some(Anchor { id, inset: 0.0 }),
        ))
    }

    fn directory_view<'a>(&self, state: &Snapshot, idle: bool) -> Element<'a, Message> {
        let mut header = row![control(
            "返回对话  Esc",
            Action::Questions(self.scope.clone())
        )]
        .spacing(6);
        if state.has_more_turns {
            header = header.push(
                control("加载更早的对话记录", Action::Older)
                    .on_press_maybe(idle.then_some(Message::Codex(Action::Older))),
            );
        }
        let mut list = column![].spacing(5).padding([0, 10]);
        for (i, entry) in questions(&state.entries).enumerate() {
            let selected = self.selected(entry.id);
            let label = format!(
                "{}{}.  {}",
                if selected { "●  " } else { "" },
                i + 1,
                question_preview(&entry.text)
            );
            // A history prepend must not retarget a press to a new row.
            list = list.push(crate::widget_identity_scope::scope_key(
                (self.scope.clone(), entry.id),
                button(text(label).size(14).wrapping(text::Wrapping::None))
                    .clip(true)
                    .padding([8, 12])
                    .width(Length::Fill)
                    .style(if selected {
                        button::primary
                    } else {
                        button::secondary
                    })
                    .on_press(self.jump(entry.id)),
            ));
        }
        column![
            header,
            scrollable(list).id(QUESTION_VIEW).height(Length::Fill)
        ]
        .spacing(8)
        .into()
    }

    fn question(&self, entries: &[Entry], previous: bool) -> Option<u64> {
        let position = self.anchor.and_then(|anchor| {
            entries
                .iter()
                .position(|e| e.id == anchor.id)
                .map(|index| (index, anchor.inset))
        });
        if previous {
            // Inside a long prompt, go back to the start of that prompt.
            let end = position.map_or(entries.len(), |(index, inset)| {
                index + usize::from(inset > 0.5)
            });
            questions(&entries[..end]).next_back()
        } else {
            // At the history loader the first question is still below us.
            let (index, inset) = position?;
            questions(&entries[index + usize::from(inset >= -0.5)..]).next()
        }
        .map(|e| e.id)
    }

    fn read(&mut self, anchor: Option<Anchor>) {
        self.anchor = anchor;
        if anchor.is_none() {
            self.unread = false;
        }
    }

    fn refresh(&mut self, old: &[Entry], new: &[Entry]) {
        if self.directory && questions(new).next().is_none() {
            self.directory = false;
        }
        let Some(anchor) = self.anchor else { return };
        let Some(first) = new.first() else {
            self.read(None);
            return;
        };
        if !new.iter().any(|e| e.id == anchor.id) {
            if anchor.id == 0 {
                // The provisional message was removed without a replacement.
                self.read(None);
                return;
            }
            self.anchor = Some(Anchor {
                id: first.id,
                inset: 0.0,
            });
        }
        // Compare the durable tail, including streaming edits within a single
        // entry. Status-only snapshots and older pages are not new messages.
        fn last(entries: &[Entry]) -> Option<&Entry> {
            entries.iter().rfind(|e| e.id != 0)
        }
        if let Some(tail) = last(new) {
            self.unread |= last(old).is_none_or(|before| {
                before.id != tail.id
                    || before.text != tail.text
                    || before.details != tail.details
                    || before.paths != tail.paths
            });
        }
    }
}

struct Transcript<'a, R: iced::advanced::Renderer> {
    content: Element<'a, Message, iced::Theme, R>,
    position: Position<'a>,
}

enum Position<'a> {
    Project(&'a Navigation, &'a Snapshot),
    Cli(usize, Option<u64>, Option<f32>),
}

#[derive(Default)]
struct ScrollOffset {
    y: f32,
    restore: bool,
}

impl iced::advanced::widget::Operation for ScrollOffset {
    // Only the outer scrollable belongs to the conversation. Code blocks and
    // disclosures can have their own independent scroll state.
    fn traverse(&mut self, _: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation)) {}

    fn scrollable(
        &mut self,
        _: Option<&Id>,
        _: iced::Rectangle,
        _: iced::Rectangle,
        translation: iced::Vector,
        state: &mut dyn iced::advanced::widget::operation::Scrollable,
    ) {
        if self.restore {
            state.scroll_to(operation::AbsoluteOffset {
                x: None,
                y: Some(self.y),
            });
        } else {
            self.y = translation.y;
        }
    }
}

impl<R: iced::advanced::Renderer> Transcript<'_, R> {
    fn offset(&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &R) -> f32 {
        let mut offset = ScrollOffset::default();
        self.content
            .as_widget_mut()
            .operate(tree, layout, renderer, &mut offset);
        offset.y
    }

    fn rows<'a>(state: &'a Snapshot, content: Layout<'a>) -> impl Iterator<Item = (u64, f32)> + 'a {
        let top = content.bounds().y;
        content
            .children()
            .skip(usize::from(state.has_more_turns))
            .zip(&state.entries)
            .map(move |(row, e)| (e.id, row.bounds().y - top))
    }
}

impl<R: iced::advanced::Renderer> Widget<Message, iced::Theme, R> for Transcript<'_, R> {
    fn tag(&self) -> tree::Tag {
        self.content.as_widget().tag()
    }
    fn state(&self) -> tree::State {
        self.content.as_widget().state()
    }
    fn children(&self) -> Vec<Tree> {
        self.content.as_widget().children()
    }
    fn diff(&self, tree: &mut Tree) {
        self.content.as_widget().diff(tree);
    }
    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &R, limits: &layout::Limits) -> layout::Node {
        let node = self.content.as_widget_mut().layout(tree, renderer, limits);
        let layout = Layout::new(&node);
        let content = layout.children().next().unwrap();
        let bottom = (content.bounds().height - layout.bounds().height).max(0.0);
        let y = match self.position {
            Position::Project(navigation, state) => navigation.anchor.and_then(|anchor| {
                Self::rows(state, content)
                    .find(|(id, _)| *id == anchor.id)
                    .map(|(_, top)| top + anchor.inset)
            }),
            Position::Cli(_, _, offset) => offset,
        }
        .unwrap_or(bottom)
        .clamp(0.0, bottom);
        self.content.as_widget_mut().operate(
            tree,
            layout,
            renderer,
            &mut ScrollOffset { y, restore: true },
        );
        node
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &R,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        // Iced's on_scroll fires on re-layout too. Only a change during event
        // handling is a deliberate wheel, drag, auto-scroll or touch action.
        let before = self.offset(tree, layout, renderer);
        self.content.as_widget_mut().update(
            tree, event, layout, cursor, renderer, clipboard, shell, viewport,
        );
        let y = self.offset(tree, layout, renderer);
        if y == before {
            return;
        }
        let content = layout.children().next().unwrap();
        let at_end = y + layout.bounds().height >= content.bounds().height - 1.0;
        let (navigation, state) = match self.position {
            Position::Cli(owner, epoch, _) => {
                shell.publish(Message::Codex(Action::ReadCli(
                    owner,
                    epoch,
                    (!at_end).then_some(y),
                )));
                return;
            }
            Position::Project(navigation, state) => (navigation, state),
        };
        let anchor = if at_end {
            None
        } else {
            let mut rows = Self::rows(state, content);
            let first = rows.next();
            rows.take_while(|(_, top)| *top <= y)
                .last()
                .or(first)
                .map(|(id, top)| Anchor { id, inset: y - top })
        };
        shell.publish(Message::Codex(Action::Read(
            navigation.scope.clone(),
            anchor,
        )));
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &R,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(tree, layout, renderer, operation);
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut R,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content
            .as_widget()
            .draw(tree, renderer, theme, style, layout, cursor, viewport);
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &R,
    ) -> mouse::Interaction {
        self.content
            .as_widget()
            .mouse_interaction(tree, layout, cursor, viewport, renderer)
    }

    fn overlay<'a>(
        &'a mut self,
        tree: &'a mut Tree,
        layout: Layout<'a>,
        renderer: &R,
        viewport: &Rectangle,
        translation: iced::Vector,
    ) -> Option<overlay::Element<'a, Message, iced::Theme, R>> {
        self.content
            .as_widget_mut()
            .overlay(tree, layout, renderer, viewport, translation)
    }
}

#[derive(Default)]
struct Composer {
    input: text_editor::Content,
    edits: u64,
    images: Vec<Attachment<crate::file_preview::WorkspaceImage>>,
    unconfirmed: bool,
}

struct PendingSend {
    previous_user: u64,
    message: Composer,
}

fn progress_caption(state: &Snapshot) -> Option<String> {
    let thinking = state
        .reasoning_summary
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    let Some(plan) = state
        .active_plan
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    else {
        return thinking.map(|summary| format!("思考中 · {}", single_line_preview(summary)));
    };
    let mut total = 0;
    let mut done = 0;
    let mut active = None;
    for line in plan.lines() {
        if line.starts_with("✓ ") {
            done += 1;
        } else if let Some(step) = line.strip_prefix("▸ ") {
            active = Some(step);
        } else if !line.starts_with("○ ") {
            continue;
        }
        total += 1;
    }
    let counts = if total > 0 {
        format!(" {done}/{total}")
    } else {
        String::new()
    };
    let status = if thinking.is_some() {
        " · 思考中"
    } else {
        ""
    };
    let detail = single_line_preview(active.unwrap_or(plan));
    Some(format!("计划{counts}{status} · {detail}"))
}

#[derive(Default)]
struct Draft {
    active: Composer,
    saved: VecDeque<Composer>,
}

impl Draft {
    fn composer_empty(&self) -> bool {
        self.active.images.is_empty() && self.active.input.is_empty()
    }

    fn is_empty(&self) -> bool {
        self.saved.is_empty() && self.composer_empty()
    }

    fn save_unconfirmed(&mut self, pending: PendingSend) {
        self.saved.push_back(Composer {
            unconfirmed: true,
            ..pending.message
        });
    }

    fn recover(&mut self) -> bool {
        self.composer_empty() && self.switch()
    }

    fn switch(&mut self) -> bool {
        let Some(next) = self.saved.pop_back() else {
            return false;
        };
        if !self.composer_empty() {
            // Rotate the outgoing draft to the far end, keeping every
            // message reachable even after several unconfirmed sends.
            self.saved.push_front(std::mem::take(&mut self.active));
        }
        self.active = next;
        true
    }

    fn checked_attachments(&self, root: &Path) -> Result<Vec<Attachment>, String> {
        let mut paths = Vec::new();
        for item in &self.active.images {
            let image = match item {
                Attachment::Pasted(image) => {
                    paths.push(Attachment::Pasted(image.clone()));
                    continue;
                }
                Attachment::File(image) => image,
            };
            if &crate::file_preview::WorkspaceImage::check(root, &image.path)? != image {
                return Err("图片已变化，请移除后重新确认添加".into());
            }
            paths.push(Attachment::File(image.path.clone()));
        }
        Ok(paths)
    }
}

pub(crate) struct Panel {
    root: String,
    client: Option<Client>,
    state: Arc<Snapshot>,
    replies: Vec<ReplyCache>,
    draft: Draft,
    drafts: HashMap<(String, Option<String>), Draft>,
    owner: Id,
    turn: Id,
    pending: Option<PendingSend>,
    steering: steering::State,
    switch_focus: Option<focus::Destination>,
    switching: bool,
    image_path: Option<String>,
    search: Option<ConversationSearch>,
    files: Option<files::Index>,
    file_picks: Vec<files::Pick>,
    file_reviews: files::Reviews,
    file_notes: Vec<files::Note>,
    review_memory: files::Memory,
    progress_open: bool,
    navigation: Navigation,
    history_filter: String,
    expanded: HashSet<u64>,
    error: Option<String>,
    history: bool,
    close_confirmation: Option<Id>,
    confirm_full: Option<u64>,
    paste_fallback: bool,
    reading_image: Option<Id>,
}

impl Panel {
    pub(crate) fn connected(&self) -> bool {
        self.client.is_some()
    }

    pub(crate) fn preview_scope(&self, root: &Path) -> Option<&Id> {
        (root == Path::new(&self.state.root)).then_some(&self.navigation.scope)
    }

    fn toggle_progress(&mut self, turn: &Id) -> Task<Message> {
        if &self.turn != turn
            || self.state.active_plan.is_none() && self.state.reasoning_summary.is_none()
        {
            return Task::none();
        }
        self.progress_open = !self.progress_open;
        if self.history || self.state.approval.is_some() || self.navigation.directory {
            return Task::none();
        }
        operation::focus(
            if let Some(files) = self
                .files
                .as_ref()
                .filter(|f| !f.reviewing() || f.editing())
            {
                files.focus()
            } else if self.image_path.is_some() {
                IMAGE_INPUT
            } else if self.search.is_some() {
                SEARCH_INPUT
            } else {
                self.owner.clone()
            },
        )
    }

    fn progress_view<'a>(&'a self, caption: String, compact: bool) -> Element<'a, Message> {
        let label = if self.progress_open {
            "收起"
        } else {
            "展开"
        };
        let title = button(
            row![
                container(text(caption).size(12).wrapping(text::Wrapping::None))
                    .clip(true)
                    .width(Length::Fill),
                text(label).size(12)
            ]
            .spacing(8),
        )
        .padding([5, 9])
        .width(Length::Fill)
        .style(button::secondary)
        .on_press(Message::Codex(Action::Progress(self.turn.clone())));
        let mut view = column![title].spacing(4);
        if self.progress_open {
            let mut details = column![].spacing(6).width(Length::Fill).padding([2, 10]);
            for (heading, value) in [
                ("当前计划", &self.state.active_plan),
                ("思考摘要", &self.state.reasoning_summary),
            ] {
                if let Some(value) = value {
                    details = details.push(text(heading).size(12)).push(
                        text(jterm_core::review_input::safe_multiline_display(
                            value,
                            usize::MAX,
                        ))
                        .size(13)
                        .wrapping(text::Wrapping::WordOrGlyph),
                    );
                }
            }
            view = view.push(scrollable(details).height(Length::Fixed(if compact {
                74.
            } else {
                124.
            })));
        }
        crate::widget_identity_scope::scope_key(self.turn.clone(), view)
    }

    fn can_send(&self) -> bool {
        self.connected()
            && !self.switching
            && self.pending.is_none()
            && !self.history
            && self.files.is_none()
            && !self.navigation.directory
            && self.image_path.is_none()
            && self.state.ready
            && !self.state.running
            && self.state.approval.is_none()
            && self.reading_image.as_ref() != Some(&self.owner)
            && self.confirm_full.is_none()
            && (!self.draft.active.input.text().trim().is_empty()
                || !self.draft.active.images.is_empty())
    }

    fn can_switch_draft(&self) -> bool {
        !self.switching
            && self.pending.is_none()
            && !self.state.running
            && self.state.approval.is_none()
            && !self.history
            && self.files.is_none()
            && !self.navigation.directory
            && self.image_path.is_none()
            && self.close_confirmation.is_none()
    }

    fn can_submit_shortcut(&self) -> bool {
        self.draft.active.images.is_empty() && self.can_send()
    }

    pub(crate) fn escape_action(&self) -> Action {
        if self.close_confirmation.is_some() {
            Action::CancelClose
        } else if self.history {
            Action::History
        } else if let Some(files) = &self.files {
            files.escape()
        } else if self.navigation.directory {
            Action::Questions(self.navigation.scope.clone())
        } else if self.image_path.is_some() {
            Action::ImagePicker(self.owner.clone())
        } else if self.search.is_some() {
            Action::FindClose
        } else if self.state.running {
            Action::Stop(self.turn.clone())
        } else {
            Action::Close
        }
    }

    fn read(&mut self, scope: &Id, anchor: Option<Anchor>) {
        if scope != &self.navigation.scope
            || self.history
            || self
                .files
                .as_ref()
                .is_some_and(|f| !f.reviewing() || f.editing())
            || self
                .search
                .as_ref()
                .is_some_and(|s| !s.query.trim().is_empty())
            || anchor.is_some_and(|a| !self.state.entries.iter().any(|e| e.id == a.id))
        {
            return;
        }
        self.navigation.directory = false;
        self.navigation.read(anchor);
    }

    fn reveal_hit(&mut self, token: &Id) {
        self.refresh();
        if self.switching
            || self.history
            || self.image_path.is_some()
            || self.close_confirmation.is_some()
        {
            return;
        }
        let Some(search) = self
            .search
            .as_ref()
            .filter(|s| s.reveal.as_ref() == Some(token))
        else {
            return;
        };
        if let Some(id) = search.current() {
            self.reveal_entry(id);
        }
    }

    fn reveal_entry(&mut self, id: u64) {
        let Some(entry) = self.state.entries.iter().find(|e| e.id != 0 && e.id == id) else {
            return;
        };
        if entry.kind == "activity" {
            self.expanded.insert(entry.id);
        }
        self.search = None;
        self.navigation.read(Some(Anchor {
            id: entry.id,
            inset: 0.0,
        }));
    }

    fn toggle_questions(&mut self, scope: &Id) -> Task<Message> {
        if scope == &self.navigation.scope
            && !self.history
            && self.files.is_none()
            && self.search.is_none()
            && self.image_path.is_none()
            && questions(&self.state.entries).next().is_some()
        {
            self.navigation.directory = !self.navigation.directory;
            if self.navigation.directory {
                let entries = &self.state.entries;
                if let Some(i) = questions(entries).position(|e| self.navigation.selected(e.id)) {
                    let y = i as f32 / (questions(entries).count() - 1).max(1) as f32;
                    return operation::snap_to(
                        QUESTION_VIEW,
                        operation::RelativeOffset { x: 0.0, y },
                    );
                }
            }
        }
        Task::none()
    }

    fn can_append(&self) -> bool {
        !self.switching
            && self.state.ready
            && self.state.approval.is_none()
            && !self.history
            && !self.navigation.directory
            && self.image_path.is_none()
            && self.close_confirmation.is_none()
    }

    fn draft_action(&self, entry: &Entry) -> Option<&'static str> {
        if !self.can_append()
            || self.files.is_some()
            || entry.id == 0
            || entry.text.trim().is_empty()
        {
            return None;
        }
        match entry.kind.as_str() {
            "user" => Some("复用"),
            "assistant" => Some("引用"),
            _ => None,
        }
    }

    fn draft_source(&mut self, owner: &Id, id: u64, shown: &str) -> Option<&Entry> {
        // A resume, history eviction or approval can arrive before the click.
        self.refresh();
        if owner != &self.owner {
            return None;
        }
        let entry = self.state.entries.iter().find(|e| e.id == id)?;
        self.draft_action(entry)?;
        if shown.trim().is_empty() {
            return None;
        }
        // A streaming reply can grow between painting and handling the
        // click. Quote only the displayed prefix, never later tokens.
        if entry.text != shown && !(entry.kind == "assistant" && entry.text.starts_with(shown)) {
            self.error = Some("消息已更新，请确认内容后重试。".into());
            return None;
        }
        Some(entry)
    }

    fn add_to_draft(&mut self, owner: &Id, id: u64, shown: &str) -> bool {
        let Some(entry) = self.draft_source(owner, id, shown) else {
            return false;
        };
        let quote = entry.kind == "assistant";
        self.append_to_draft(shown, quote)
    }

    fn quote_code(&mut self, owner: &Id, id: u64, index: usize, shown: &str) -> bool {
        if self
            .draft_source(owner, id, shown)
            .is_none_or(|e| e.kind != "assistant")
        {
            return false;
        }
        // Reparse the exact rendered revision, including an unfinished fence.
        let Some(MdBlock::Code { lang, code }) =
            parse_markdown_blocks(shown).into_iter().nth(index)
        else {
            return false;
        };
        if code.trim().is_empty() {
            return false;
        }
        let code = code.replace("\r\n", "\n").replace('\r', "\n");
        let longest = code.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat((longest + 1).max(3));
        let lang = code_language(&lang);
        self.append_to_draft(&format!("{fence}{lang}\n{code}\n{fence}\n\n"), false)
    }

    fn append_to_draft(&mut self, shown: &str, quote: bool) -> bool {
        let mut body = self.draft.active.input.text();
        if !body.is_empty() {
            // Reuse the blank line left by a previous quote without
            // stripping any whitespace the user already typed.
            if !body.ends_with('\n') {
                body.push('\n');
            }
            if !body.ends_with("\n\n") && !body.ends_with("\n\r\n") {
                body.push('\n');
            }
        }
        if quote {
            let reply = shown.replace("\r\n", "\n").replace('\r', "\n");
            for line in reply.split('\n') {
                body.push_str("> ");
                body.push_str(line);
                body.push('\n');
            }
            body.push('\n');
        } else {
            body.push_str(shown);
        }
        if body.len() > MAX_PROMPT_BYTES {
            self.error = Some("追加后将超过 128 KiB，草稿未更改。".into());
            return false;
        }
        self.draft.active.input = text_editor::Content::with_text(&body);
        self.draft
            .active
            .input
            .perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
        // Invalidate queued submits that predate this change. Do not copy
        // historical attachments or alter the current draft's image list.
        self.owner = Id::unique();
        self.error = None;
        true
    }

    fn request_close(&mut self) -> bool {
        if self.close_confirmation.is_some() {
            return false;
        }
        if self.draft.is_empty()
            && self.file_notes.is_empty()
            && !self.review_memory.has_notes()
            && self.files.as_ref().is_none_or(|files| !files.editing())
            && self.drafts.is_empty()
            && self.pending.is_none()
            && !matches!(self.steering, steering::State::Waiting(_))
            && self.image_path.as_deref().is_none_or(str::is_empty)
        {
            return true;
        }
        // The close dialog ignores background UI actions. Retire outstanding
        // reads now so cancelling close cannot leave the send button blocked.
        if self.reading_image.take().is_some() {
            self.owner = Id::unique();
        }
        self.paste_fallback = false;
        self.confirm_full = None;
        self.close_confirmation = Some(Id::unique());
        false
    }

    pub(crate) fn search_key(
        &self,
        key: &keyboard::Key,
        mods: keyboard::Modifiers,
    ) -> Option<Action> {
        if self.close_confirmation.is_some() || self.history || self.image_path.is_some() {
            return None;
        }
        match key {
            keyboard::Key::Character(k)
                if mods == keyboard::Modifiers::CTRL && k.eq_ignore_ascii_case("f") =>
            {
                Some(Action::Find)
            }
            keyboard::Key::Named(keyboard::key::Named::F3)
                if self.search.is_some()
                    && (mods.is_empty() || mods == keyboard::Modifiers::SHIFT) =>
            {
                Some(Action::FindStep(mods.shift()))
            }
            _ => None,
        }
    }

    fn composer_binding(
        &self,
        key: text_editor::KeyPress,
        queued_edit: bool,
    ) -> Option<text_editor::Binding<Message>> {
        if crate::ai_chats::composer_submit_key(&key, false) {
            return Some(text_editor::Binding::Custom(Message::Codex(
                Action::SubmitShortcut(
                    self.can_submit_shortcut()
                        .then(|| (self.owner.clone(), self.turn.clone())),
                ),
            )));
        }
        if matches!(key.status, text_editor::Status::Focused { .. }) {
            if let Some(action) = self.search_key(&key.key, key.modifiers) {
                return Some(text_editor::Binding::Custom(Message::Codex(action)));
            }
        }
        // iced reads the selection synchronously, but publishes edits and
        // selection changes for later. When e.g. Select All and Copy share
        // a frame, read the selection after those earlier actions instead.
        use text_editor::Binding;
        match Binding::from_key_press(key)? {
            // Iced emits Edit::Paste synchronously for text. Probe image
            // targets only if that event was absent, preserving caret order.
            #[cfg(target_os = "linux")]
            Binding::Paste => Some(Binding::Sequence(vec![
                Binding::Custom(Message::Codex(Action::PasteStart(
                    self.owner.clone(),
                    self.turn.clone(),
                ))),
                Binding::Paste,
                Binding::Custom(Message::Codex(Action::PasteFallback(
                    self.owner.clone(),
                    self.turn.clone(),
                ))),
            ])),
            binding @ (Binding::Copy | Binding::Cut) if queued_edit => {
                Some(Binding::Custom(Message::Codex(Action::DraftSelection {
                    owner: self.owner.clone(),
                    turn: self.turn.clone(),
                    cut: matches!(binding, Binding::Cut),
                })))
            }
            other => Some(other),
        }
    }

    fn edit_draft(&mut self, action: text_editor::Action) {
        if let text_editor::Action::Edit(text_editor::Edit::Paste(text)) = &action {
            if text.is_empty() {
                return;
            }
            self.paste_fallback = false;
        }
        // Keep focus and queued keystrokes, but retire any follow-up tied to
        // the previous text even when an edit later restores identical bytes.
        if matches!(action, text_editor::Action::Edit(_)) {
            self.draft.active.edits = self.draft.active.edits.wrapping_add(1);
        }
        self.draft.active.input.perform(action);
        if self.draft.composer_empty() {
            self.draft.active.unconfirmed = false;
        }
    }

    fn draft_selection(&mut self, owner: &Id, turn: &Id, cut: bool) -> Option<String> {
        if owner != &self.owner
            || turn != &self.turn
            || self.switching
            || self.state.approval.is_some()
        {
            return None;
        }
        let selection = self
            .draft
            .active
            .input
            .selection()
            .filter(|s| !s.is_empty())?;
        if cut {
            self.edit_draft(text_editor::Action::Edit(text_editor::Edit::Delete));
        }
        Some(selection)
    }

    fn new(root: String) -> Self {
        Self {
            root,
            client: None,
            state: Arc::default(),
            replies: Vec::new(),
            draft: Draft::default(),
            drafts: HashMap::new(),
            owner: Id::unique(),
            turn: Id::unique(),
            pending: None,
            steering: steering::State::Idle,
            switch_focus: None,
            switching: false,
            image_path: None,
            search: None,
            files: None,
            file_picks: Vec::new(),
            file_reviews: HashMap::new(),
            file_notes: Vec::new(),
            review_memory: files::Memory::default(),
            progress_open: false,
            navigation: Navigation::new(),
            history_filter: String::new(),
            expanded: HashSet::new(),
            error: None,
            history: false,
            close_confirmation: None,
            confirm_full: None,
            paste_fallback: false,
            reading_image: None,
        }
    }

    fn refresh(&mut self) -> bool {
        let Some(client) = &self.client else {
            return false;
        };
        let next = client.snapshot();
        if self.state.revision == next.revision && Arc::ptr_eq(&self.state, &next) {
            return false;
        }
        self.apply_snapshot(next);
        true
    }

    fn apply_snapshot(&mut self, next: Arc<Snapshot>) {
        if self.state.revision != next.revision || self.state.thread_id != next.thread_id {
            self.confirm_full = None;
        }
        let project_changed = self.state.root != next.root;
        let changed = project_changed || self.state.thread_id != next.thread_id;
        self.reconcile_steer(&next, changed);
        // thread/start assigns an id after the first send. Follow-up text typed
        // while that request was in flight already belongs to this new thread.
        let assigned = self.pending.is_some()
            && !project_changed
            && self.state.thread_id.is_none()
            && next.thread_id.is_some();
        if changed && !assigned {
            if let Some(pending) = self.pending.take() {
                self.draft.save_unconfirmed(pending);
            }
            let draft = std::mem::take(&mut self.draft);
            if !self.state.root.is_empty() && !draft.is_empty() {
                self.drafts.insert(
                    (self.state.root.clone(), self.state.thread_id.clone()),
                    draft,
                );
            }
            self.draft = self
                .drafts
                .remove(&(next.root.clone(), next.thread_id.clone()))
                .unwrap_or_default();
            self.owner = Id::unique();
            self.turn = Id::unique();
            self.search = None;
            self.navigation = Navigation::new();
            self.image_path = None;
            self.expanded.clear();
            self.error = None;
        }
        if project_changed {
            self.history = false;
            self.history_filter.clear();
        }
        if changed || next.ready && !next.running || next.error.is_some() {
            self.switching = false;
        }
        // Queue admission alone does not confirm turn/start. The server's
        // temporary local echo uses id 0. A new durable user item means the
        // turn was accepted even if a later tool or model request fails.
        if let Some(pending) = self.pending.take() {
            let accepted = next
                .entries
                .iter()
                .rfind(|e| e.kind == "user")
                .filter(|e| e.id > pending.previous_user);
            if let Some(question) = accepted {
                if let Some(anchor) = self.navigation.anchor.as_mut().filter(|a| a.id == 0) {
                    anchor.id = question.id;
                }
            } else if next.running {
                self.pending = Some(pending);
            } else {
                // A plain idle snapshot may mean that the user item was
                // already evicted. Offer manual recovery in that case.
                self.draft.save_unconfirmed(pending);
                if (next.error.is_some() || !next.ready || next.thread_id.is_none())
                    && self.draft.recover()
                {
                    self.owner = Id::unique();
                }
            }
        }
        // Cache slots mirror the current transcript, never another thread.
        // Revisions can change text or file labels in place, including the
        // live tail. A page shift invalidates any displaced slots as well.
        if changed {
            self.replies.clear();
        }
        self.replies
            .resize_with(next.entries.len(), ReplyCache::default);
        for ((slot, before), after) in self
            .replies
            .iter_mut()
            .zip(&self.state.entries)
            .zip(&next.entries)
        {
            if slot.get_mut().is_some()
                && (before.id != after.id
                    || before.kind != after.kind
                    || before.text != after.text
                    || before.paths != after.paths)
            {
                *slot.get_mut() = None;
            }
        }
        self.navigation.refresh(&self.state.entries, &next.entries);
        if let Some(search) = &mut self.search {
            search.refresh(&next.entries);
        }
        self.reconcile_review(&next);
        if changed || next.active_plan.is_none() && next.reasoning_summary.is_none() {
            self.progress_open = false;
        }
        self.expanded
            .retain(|id| next.entries.iter().any(|e| e.id == *id));
        self.state = next;
    }

    fn can_resume(&self, thread: &str) -> bool {
        // Selecting the active row must not reload a healthy transcript.
        // The core may already have selected it when its first page fails.
        self.state.thread_id.as_deref() != Some(thread)
            || (self.state.ready
                && !self.state.running
                && self.state.error.is_some()
                && self.state.entries.is_empty()
                && !self.state.has_more_turns)
    }

    fn retry_thread(&self, owner: &Id, revision: u64) -> Option<&str> {
        // When the last reading mark expires, the current thread can leave
        // @review. Resolve retries against the unfiltered conversation list.
        let id = self.state.thread_id.as_deref()?;
        (&self.owner == owner
            && self.state.revision == revision
            && !self.switching
            && self.pending.is_none()
            && self.state.approval.is_none()
            && !self.files.as_ref().is_some_and(files::Index::editing)
            && self.can_resume(id)
            && self.state.threads.iter().any(|t| t.id == id))
        .then_some(id)
    }

    fn retry_button(&self, action: Action) -> Element<'static, Message> {
        // Check the identity at press time as well as when dispatching.
        // Iced obtains the callback from the frame that receives release.
        crate::widget_identity_scope::scope_key(
            (
                self.owner.clone(),
                self.state.thread_id.clone(),
                self.state.revision,
            ),
            control("重试加载", action).style(button::primary),
        )
    }

    fn has_draft(&self, thread: &str) -> bool {
        if self.state.thread_id.as_deref() == Some(thread) {
            !self.draft.is_empty()
        } else {
            self.drafts
                .contains_key(&(self.state.root.clone(), Some(thread.to_owned())))
        }
    }

    fn matching_threads(&self) -> Vec<&Thread> {
        let query = self.history_filter.trim().to_lowercase();
        let (first, rest) = query
            .split_once(char::is_whitespace)
            .unwrap_or((&query, ""));
        // Only the first whole word can be a filter. A doubled @ searches
        // for the literal prefix, even when the following word is reserved.
        let needle = match first {
            "@review" | "@draft" | "@work" | "@both" => rest.trim_start(),
            "@@draft" | "@@review" | "@@work" | "@@both" => &query[1..],
            _ => &query,
        };
        self.state
            .threads
            .iter()
            .filter(|thread| {
                let include = match first {
                    "@review" => self.has_review(&thread.id),
                    "@draft" => self.has_draft(&thread.id),
                    "@work" => self.has_draft(&thread.id) || self.has_review(&thread.id),
                    "@both" => self.has_draft(&thread.id) && self.has_review(&thread.id),
                    _ => true,
                };
                include
                    && (needle.is_empty()
                        || thread.title.to_lowercase().contains(needle)
                        || thread.id.to_lowercase().contains(needle))
            })
            .collect()
    }

    fn history_row(
        &self,
        thread: &Thread,
        idle: bool,
        retry: Option<&Action>,
    ) -> Element<'static, Message> {
        let id = &thread.id;
        let active = self.state.thread_id.as_ref() == Some(id);
        let draft = self.has_draft(id);
        let resume = if active {
            retry.cloned()
        } else {
            idle.then(|| Action::Resume(id.clone()))
        };
        let archive = (idle && !draft).then(|| Action::Archive(id.clone()));
        let label = format!(
            "{}{}{}{}{}",
            if active { "●  " } else { "" },
            if active && resume.is_some() {
                "[重试] "
            } else {
                ""
            },
            if draft { "[草稿] " } else { "" },
            if self.has_review(id) { "[审查] " } else { "" },
            thread.title
        );
        // Iced retains pressed buttons by position. A filter or refresh may
        // replace the row before release, even with an identical title.
        crate::widget_identity_scope::scope_key(
            (
                self.owner.clone(),
                id.clone(),
                active.then_some(self.state.revision),
                resume.is_some(),
                archive.is_some(),
            ),
            row![
                button(text(label).size(13))
                    .padding([8, 12])
                    .width(Length::Fill)
                    .style(if active {
                        button::primary
                    } else {
                        button::secondary
                    })
                    .on_press_maybe(resume.map(Message::Codex)),
                button(text("归档").size(13))
                    .padding([6, 10])
                    .style(button::secondary)
                    .on_press_maybe(archive.map(Message::Codex)),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
    }

    fn attach(&mut self) -> Result<(), String> {
        let Some(path) = &self.image_path else {
            return Ok(());
        };
        if self.draft.active.images.len() >= MAX_IMAGES {
            return Err("每条消息最多添加 8 张图片".into());
        }
        let image = crate::file_preview::WorkspaceImage::check(Path::new(&self.state.root), path)?;
        if !self
            .draft
            .active
            .images
            .iter()
            .any(|other| matches!(other,Attachment::File(file) if file.path == image.path))
        {
            self.draft.active.images.push(Attachment::File(image));
            // A click queued before this attachment was shown cannot send it.
            self.owner = Id::unique();
        }
        self.image_path = None;
        Ok(())
    }

    fn send(&mut self, owner: Id, turn: Id, shortcut: bool) -> Result<(), String> {
        // A resume can finish between the last UI tick and a queued click.
        self.refresh();
        if self.owner != owner
            || self.turn != turn
            || !self.can_send()
            || shortcut && !self.draft.active.images.is_empty()
        {
            return Ok(());
        }
        let paths = self
            .draft
            .checked_attachments(Path::new(&self.state.root))?;
        let Some(client) = &self.client else {
            return Ok(());
        };
        client.send_with_attachments(&self.draft.active.input.text(), paths)?;
        self.mark_queued();
        Ok(())
    }

    fn mark_queued(&mut self) {
        // Keep the focused editor and its queued edits for the follow-up.
        // Old submit and stop actions may not cross this turn boundary.
        self.turn = Id::unique();
        self.progress_open = false;
        self.pending = Some(PendingSend {
            previous_user: self
                .state
                .entries
                .iter()
                .filter(|e| e.kind == "user")
                .map(|e| e.id)
                .max()
                .unwrap_or(0),
            message: std::mem::take(&mut self.draft.active),
        });
    }
}

fn control<'a>(label: impl Into<String>, a: Action) -> iced::widget::Button<'a, Message> {
    button(text(label.into()).size(13))
        .padding([6, 10])
        .style(button::secondary)
        .on_press(Message::Codex(a))
}

fn bubble<'a>(value: &str, accent: Color, selected: bool) -> Element<'a, Message> {
    container(
        container(text(value.to_owned()).size(15))
            .padding([10, 14])
            .style(move |_| container::Style {
                background: Some(Color { a: 0.20, ..accent }.into()),
                border: iced::border::rounded(14).color(accent).width(if selected {
                    1.5
                } else {
                    0.0
                }),
                ..Default::default()
            }),
    )
    .align_right(Length::Fill)
    .into()
}

// Opening a search or directory replaces the transcript widget tree.
// Keep the layout of inert rich text only, so returning does not reshape
// every historical paragraph. Controls, approvals and draft callbacks
// always come from the live view, never from this cache.
type TextSpans = Vec<iced::widget::text::Span<'static>>;
type ReplyCache = RefCell<Option<RenderedReply>>;
struct RenderedReply {
    palette: (Color, Color, bool),
    blocks: Vec<(MdBlock, Option<Paragraph>)>,
    retained_spans: usize,
}

struct RichLayout {
    text: Element<'static, Message>,
    tree: Tree,
}

#[derive(Clone)]
struct Paragraph(Rc<RefCell<RichLayout>>);

impl Widget<Message, iced::Theme, iced::Renderer> for Paragraph {
    fn size(&self) -> Size<Length> {
        self.0.borrow().text.as_widget().size()
    }

    fn layout(
        &mut self,
        _: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let RichLayout { text, tree } = &mut *self.0.borrow_mut();
        text.as_widget_mut().layout(tree, renderer, limits)
    }

    fn draw(
        &self,
        _: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let RichLayout { text, tree } = &*self.0.borrow();
        text.as_widget()
            .draw(tree, renderer, theme, style, layout, cursor, viewport);
    }
}

fn paragraph<'a>(
    slot: &mut Option<Paragraph>,
    retained: &mut usize,
    size: f32,
    code: bool,
    build: impl FnOnce() -> TextSpans,
) -> Element<'a, Message> {
    if let Some(cached) = slot {
        return Element::new(cached.clone());
    }
    let spans = build();
    let count = spans.len();
    let rich = rich_text::<(), Message, _, _>(spans).size(size);
    let rich: Element<'static, Message> = if code {
        rich.font(iced::Font::MONOSPACE)
    } else {
        rich
    }
    .into();
    // Bound the extra storage for token-dense code, independently of the
    // renderer's own paragraph state and the core's history byte cap.
    if *retained + count > 2048 {
        return rich;
    }
    *retained += count;
    let tree = Tree::new(rich.as_widget());
    let cached = Paragraph(Rc::new(RefCell::new(RichLayout { text: rich, tree })));
    *slot = Some(cached.clone());
    Element::new(cached)
}

fn inline_spans(source: &str, base_fg: Color, light: bool) -> TextSpans {
    let bold_fg = if light {
        Color::from_rgb8(15, 23, 42)
    } else {
        Color::from_rgb8(244, 248, 255)
    };
    let code_fg = if light {
        Color::from_rgb8(15, 118, 110)
    } else {
        Color::from_rgb8(125, 207, 255)
    };
    let code_bg = if light {
        Color::from_rgb8(226, 232, 240)
    } else {
        Color::from_rgb8(22, 34, 54)
    };
    let muted_fg = if light {
        Color::from_rgb8(100, 116, 139)
    } else {
        Color::from_rgb8(142, 160, 188)
    };
    let mut spans = Vec::new();
    for item in parse_markdown_inlines(source) {
        match item {
            MdInline::Plain(s) => spans.push(span(s).color(base_fg)),
            MdInline::Bold(s) => spans.push(span(s).color(bold_fg).font(iced::Font {
                weight: iced::font::Weight::Bold,
                ..iced::Font::DEFAULT
            })),
            MdInline::Italic(s) => spans.push(span(s).color(base_fg).font(iced::Font {
                style: iced::font::Style::Italic,
                ..iced::Font::DEFAULT
            })),
            MdInline::Code(s) => spans.push(
                span(format!(" {s} "))
                    .color(code_fg)
                    .background(code_bg)
                    .font(iced::Font::MONOSPACE),
            ),
            MdInline::Strike(s) => spans.push(span(s).color(muted_fg).strikethrough(true)),
        }
    }
    spans
}

fn highlighted_code_view<'a>(
    code: &str,
    lang_tag: &str,
    light: bool,
    cache: &mut Option<Paragraph>,
    retained: &mut usize,
) -> Element<'a, Message> {
    let default_fg = if light {
        Color::from_rgb8(30, 41, 59)
    } else {
        Color::from_rgb8(204, 222, 248)
    };
    let lang = Language::from_fence_tag(lang_tag).unwrap_or(Language::Plain);
    if lang == Language::Plain || code.len() > 64 * 1024 {
        return text(code.to_owned())
            .size(13)
            .font(iced::Font::MONOSPACE)
            .color(default_fg)
            .wrapping(text::Wrapping::WordOrGlyph)
            .into();
    }
    paragraph(cache, retained, 13., true, || {
        let mut spans = Vec::new();
        let mut state = LineLexState::default();
        for (idx, line) in code.split('\n').enumerate() {
            if idx > 0 {
                spans.push(span("\n").color(default_fg));
            }
            let tokens = tokenize_line_stateful(line, lang, &mut state);
            let mut cursor = 0usize;
            for tok in tokens {
                if tok.range.start > cursor {
                    spans.push(span(line[cursor..tok.range.start].to_owned()).color(default_fg));
                }
                let [r, g, b] = tok.kind.rgb_for_theme(light);
                spans.push(
                    span(line[tok.range.clone()].to_owned()).color(Color::from_rgb8(r, g, b)),
                );
                cursor = tok.range.end;
            }
            if cursor < line.len() {
                spans.push(span(line[cursor..].to_owned()).color(default_fg));
            }
        }
        spans
    })
}

fn code_language(lang: &str) -> &str {
    if lang.len() <= 24
        && lang.starts_with(|c: char| c.is_ascii_alphanumeric())
        && lang
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_+.#-".contains(&b))
    {
        lang
    } else {
        ""
    }
}

fn markdown_view<'a>(
    entry: &'a Entry,
    cache: &ReplyCache,
    draft: Option<&'a Id>,
    base_fg: Color,
    dim_fg: Color,
    light: bool,
) -> Element<'a, Message> {
    // Shorten file links only after recognizing code. A Markdown example
    // inside a fence must survive rendering, copying and quoting intact.
    let palette = (base_fg, dim_fg, light);
    let mut cache = cache.borrow_mut();
    if cache.as_ref().is_some_and(|row| row.palette != palette) {
        *cache = None;
    }
    let RenderedReply {
        blocks,
        retained_spans,
        ..
    } = cache.get_or_insert_with(|| RenderedReply {
        palette,
        blocks: parse_markdown_blocks(&entry.text)
            .into_iter()
            .map(|block| (block, None))
            .collect(),
        retained_spans: 0,
    });
    let caption = |text: &str| prose(text, &entry.paths);
    if blocks.is_empty() {
        return text(caption(&entry.text))
            .size(15)
            .wrapping(text::Wrapping::WordOrGlyph)
            .into();
    }
    let mut col = column![].spacing(6).width(Length::Fill);
    for (index, (block, cached)) in blocks.iter_mut().enumerate() {
        let mut inline = |source: &str, size: f32, fg: Color| -> Element<'a, Message> {
            paragraph(cached, retained_spans, size, false, || {
                inline_spans(&caption(source), fg, light)
            })
        };
        match &*block {
            MdBlock::Heading {
                level,
                text: heading,
            } => {
                let size = match level {
                    1 => 19.0,
                    2 => 17.0,
                    _ => 15.5,
                };
                col = col.push(inline(heading, size, base_fg));
            }
            MdBlock::Paragraph(body) => {
                col = col.push(inline(body, 15.0, base_fg));
            }
            MdBlock::Bullet(body) => {
                col = col.push(
                    container(inline(&format!("• {body}"), 15.0, base_fg)).padding(iced::Padding {
                        left: 8.0,
                        ..Default::default()
                    }),
                );
            }
            MdBlock::Task {
                checked,
                text: body,
            } => {
                let mark = if *checked { "☑" } else { "☐" };
                col = col.push(
                    container(inline(&format!("{mark} {body}"), 15.0, base_fg)).padding(
                        iced::Padding {
                            left: 8.0,
                            ..Default::default()
                        },
                    ),
                );
            }
            MdBlock::Ordered { marker, text: body } => {
                col = col.push(
                    container(inline(&format!("{marker} {body}"), 15.0, base_fg)).padding(
                        iced::Padding {
                            left: 8.0,
                            ..Default::default()
                        },
                    ),
                );
            }
            MdBlock::Quote(body) => {
                col = col.push(
                    container(inline(body, 14.5, dim_fg))
                        .padding([6, 10])
                        .style(container::rounded_box),
                );
            }
            MdBlock::Code { lang, code } => {
                let language = code_language(lang);
                let label = if language.is_empty() {
                    "code"
                } else {
                    language
                };
                let quote = draft.filter(|_| !code.trim().is_empty()).map(|owner| {
                    button(text("引用代码").size(13))
                        .padding([6, 9])
                        .style(button::text)
                        .on_press_with(move || {
                            Message::Codex(Action::QuoteCode(
                                owner.clone(),
                                entry.id,
                                index,
                                entry.text.clone(),
                            ))
                        })
                });
                let head = row![
                    text(label.to_owned())
                        .size(12)
                        .color(dim_fg)
                        .width(Length::Fill)
                        .wrapping(text::Wrapping::WordOrGlyph),
                    quote,
                    control("复制代码", Action::Copy(code.clone())).style(button::text),
                ]
                .align_y(Alignment::Center);
                let body = highlighted_code_view(code, language, light, cached, retained_spans);
                let head = crate::widget_identity_scope::scope_key(
                    (draft.cloned(), entry.id, index, lang.clone(), code.clone()),
                    head,
                );
                col = col.push(
                    container(column![head, body].spacing(6))
                        .padding([8, 12])
                        .width(Length::Fill)
                        .style(container::rounded_box),
                );
            }
            MdBlock::Table { headers, rows } => {
                let mut lines = Vec::with_capacity(rows.len() + 2);
                lines.push(headers.join(" | "));
                lines.push(
                    headers
                        .iter()
                        .map(|_| "---")
                        .collect::<Vec<_>>()
                        .join(" | "),
                );
                for r in rows {
                    lines.push(r.join(" | "));
                }
                col = col.push(
                    container(
                        text(caption(&lines.join("\n")))
                            .size(13)
                            .font(iced::Font::MONOSPACE)
                            .wrapping(text::Wrapping::WordOrGlyph),
                    )
                    .padding([6, 10])
                    .style(container::rounded_box),
                );
            }
            MdBlock::Rule => {
                col = col.push(
                    text("────────────────────────────────")
                        .size(12)
                        .color(dim_fg),
                );
            }
        }
    }
    col.into()
}

fn diff_or_mono_block<'a>(content: String) -> Element<'a, Message> {
    let looks_diff = content.lines().any(|l| {
        l.starts_with("--- ")
            || l.starts_with("@@")
            || (l.starts_with('+') && !l.starts_with("+++"))
    });
    if !looks_diff || content.lines().nth(400).is_some() {
        return text(content)
            .size(13)
            .font(iced::Font::MONOSPACE)
            .wrapping(text::Wrapping::WordOrGlyph)
            .into();
    }
    let mut col = column![].spacing(1);
    for line in content.lines() {
        let mut t = text(line.to_owned())
            .size(13)
            .font(iced::Font::MONOSPACE)
            .wrapping(text::Wrapping::WordOrGlyph);
        if line.starts_with("@@") {
            t = t.color(Color::from_rgb8(96, 165, 250));
        } else if line.starts_with('+') && !line.starts_with("+++") {
            t = t.color(Color::from_rgb8(74, 222, 128));
        } else if line.starts_with('-') && !line.starts_with("---") {
            t = t.color(Color::from_rgb8(248, 113, 113));
        }
        col = col.push(t);
    }
    col.into()
}

fn format_approval(approval: &Approval) -> String {
    let mut parts = Vec::new();
    if !approval.summary.is_empty() {
        parts.push(approval.summary.clone());
    }
    if !approval.cwd.is_empty() {
        parts.push(format!("目录：{}", approval.cwd));
    }
    if !approval.command.is_empty() {
        parts.push(format!("$ {}", approval.command));
    }
    if !approval.diff.is_empty() {
        parts.push(approval.diff.clone());
    }
    if parts.is_empty() {
        approval.text.clone()
    } else {
        // The readable command and diff are bounded summaries. The frozen
        // evidence carries the full request, including long commands.
        if !approval.text.is_empty() {
            parts.push(format!("请求原文\n{}", approval.text));
        }
        jterm_core::review_input::safe_multiline_display(&parts.join("\n\n"), usize::MAX)
    }
}

fn activity<'a>(
    summary: &str,
    detail: impl FnOnce() -> String,
    expanded: bool,
    toggle: Action,
    allow_copy: bool,
) -> Element<'a, Message> {
    let mut col = column![control(
        format!("{}  {}", if expanded { "▾" } else { "▸" }, summary),
        toggle
    )
    .style(button::text)]
    .spacing(4);
    if expanded {
        let body_text = detail();
        let mut inner = column![diff_or_mono_block(body_text.clone())].spacing(6);
        if allow_copy && !body_text.is_empty() {
            inner = inner.push(
                container(control("复制详情", Action::Copy(body_text)).style(button::text))
                    .align_right(Length::Fill),
            );
        }
        col = col.push(
            container(inner)
                .padding([8, 12])
                .style(container::rounded_box),
        );
    }
    col.into()
}

/// Keep the visible caption for local Markdown references. The actual
/// destination is shown by its preview control and confirmed separately.
fn prose(raw: &str, paths: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    let mut value = raw.to_owned();
    for path in paths.into_iter().take(24) {
        let path = path.as_ref();
        if path.len() > 2048 {
            continue;
        }
        let suffix = format!("]({path})");
        let mut from = 0;
        while let Some(rel) = value[from..].find(&suffix) {
            let right = from + rel;
            let Some(left) = value[from..right].rfind('[').map(|n| from + n) else {
                from = right + suffix.len();
                continue;
            };
            let label = &value[left + 1..right];
            if label.contains(['\n', ']']) || label.is_empty() {
                from = right + suffix.len();
                continue;
            }
            let begin = if value[..left].ends_with('!') {
                left - 1
            } else {
                left
            };
            let name = label.to_owned();
            value.replace_range(begin..right + suffix.len(), &name);
            from = begin + name.len();
        }
    }
    value
}

fn file_button<'a>(path: &str, action: Action) -> Element<'a, Message> {
    let (clean, _, _) = conversation::strip_line_col(path);
    let label = path.rsplit('/').next().unwrap_or(path);
    let image = Path::new(clean)
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| {
            matches!(
                s.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"
            )
        });
    let label = label.chars().take(60).collect::<String>();
    control(
        format!("{}  {}  ↗", if image { "图片" } else { "文件" }, label),
        action,
    )
    .style(button::text)
    .into()
}

impl Session {
    fn codex_reader_height(&self, metrics: crate::terminal_view::Metrics) -> Option<f32> {
        // Split at the same source row used for extraction. Padding, an
        // overscan row or docked input can move it relative to the pane.
        let t = &self.terminal;
        let first = t.raw_row_id_at_absolute(t.scrollback_len() + Reader::first_native_row(t))?;
        let (row, _) = self.projection.raw_row_view_bounds(first)?;
        let canvas = crate::transcript_canvas::CanvasGeometry::for_view(
            &self.transcript_canvas,
            self.projection.has_canvas_head(),
            self.projection.chat_rows(),
        );
        let top = canvas.y(metrics.padding, row, metrics.cell_h);
        (top >= 4.0 * metrics.cell_h && (!t.is_cursor_visible() || row < self.cursor.0))
            .then_some(top)
    }

    pub(crate) fn codex_page_delta(&self, cell_width: f32, delta: isize) -> isize {
        let reader = &self.codex_reader;
        let width = self.terminal.vt.screen.grid.cols() as f32 * cell_width;
        if reader.raw
            || !self.allows_plain_file_preview()
            || !reader.pane_ready(&self.terminal, width, self.cursor.0)
        {
            return delta;
        }
        conversation::reader_page_delta(self.projection.scroll_offset(), delta, NATIVE_ROWS)
    }
}

impl Frost {
    pub(crate) fn codex_action(&mut self, action: Action) -> Task<Message> {
        match action {
            Action::Open => {
                if self.codex_ide.is_some() {
                    return self.codex_action(Action::Close);
                }
                self.ai_chats.is_open = false;
                self.agent_sessions.workspace_task = None;
                let root = self
                    .sessions
                    .get(self.active)
                    .filter(|_| {
                        self.tabs
                            .get(self.active_tab)
                            .is_some_and(|tab| !tab.private_title)
                    })
                    .filter(|s| s.allows_plain_file_preview() && s.observed_ssh_command().is_none())
                    .and_then(|s| s.cwd_cache.clone().or_else(|| s.cwd()))
                    .unwrap_or_default();
                self.codex_ide = Some(Panel::new(root));
                self.native_enter_ownership
                    .lock()
                    .set_codex_open(self.owner_window, true);
                return self.focus_codex_input(PROJECT_INPUT);
            }
            Action::Close | Action::DiscardAndClose(_) => {
                let Some(panel) = self.codex_ide.as_mut() else {
                    return Task::none();
                };
                let close = match action {
                    Action::DiscardAndClose(token) => {
                        panel.close_confirmation.as_ref() == Some(&token)
                    }
                    _ => {
                        panel.switch_focus = None;
                        panel.request_close()
                    }
                };
                if !close {
                    return Task::none();
                }
                self.codex_ide = None;
                self.native_enter_ownership
                    .lock()
                    .set_codex_open(self.owner_window, false);
                return Self::focus_terminal_input_widget();
            }
            Action::CancelClose => {
                if let Some(panel) = self.codex_ide.as_mut() {
                    panel.close_confirmation = None;
                }
            }
            Action::Copy(content) => {
                return iced::clipboard::write(content);
            }
            Action::Tick => {
                let mut changed = self.codex_ide.as_mut().is_some_and(Panel::refresh);
                if let Some(sess) = self
                    .sessions
                    .get_mut(self.active)
                    .filter(|s| s.codex_reader.dirty && !s.presentation_held())
                {
                    sess.codex_reader.capture(&sess.terminal);
                    changed = true;
                }
                if !changed {
                    iced_winit::redraw_control::unchanged();
                } else if let Some(id) = self.codex_ide.as_mut().and_then(Panel::take_switch_focus)
                {
                    return self.focus_codex_input(id);
                }
            }
            Action::Raw(owner, epoch)
            | Action::ReadCli(owner, epoch, _)
            | Action::Fold(owner, epoch, _)
            | Action::File(owner, epoch, _) => {
                let Some(sess) = self.sessions.get_mut(self.active).filter(|s| {
                    s.id == owner
                        && s.terminal
                            .inline_text_scope()
                            .is_some_and(|(_, e)| e == epoch)
                }) else {
                    return Task::none();
                };
                let reader = &mut sess.codex_reader;
                if reader.scope != Some(epoch) || reader.model.blocked {
                    return Task::none();
                }
                match action {
                    Action::Raw(..) => reader.raw = !reader.raw,
                    _ if reader.raw => return Task::none(),
                    Action::ReadCli(_, _, offset) => reader.read(offset),
                    Action::Fold(_, _, id) => {
                        if !reader.expanded.insert(id) {
                            reader.expanded.remove(&id);
                        }
                    }
                    Action::File(_, _, path) => return self.begin_file_preview(owner, &path, None),
                    _ => {}
                }
            }
            other => {
                let Some(panel) = &mut self.codex_ide else {
                    return Task::none();
                };
                // A later user interaction owns focus, even if a previous
                // thread/resume response has not reached the panel yet.
                panel.switch_focus = None;
                if panel.close_confirmation.is_some() {
                    return Task::none();
                }
                if panel.files.as_ref().is_some_and(files::Index::editing)
                    && matches!(other, Action::Find | Action::History)
                {
                    return Task::none();
                }
                match other {
                    Action::Root(root) if !panel.connected() => panel.root = root,
                    Action::Questions(scope) => return panel.toggle_questions(&scope),
                    Action::Files(scope) => return panel.open_files(&scope),
                    Action::Progress(turn) => return panel.toggle_progress(&turn),
                    Action::FilesFilter(session, query) => {
                        if let Some(files) = panel
                            .files
                            .as_mut()
                            .filter(|f| f.session == session && !f.editing())
                        {
                            files.set_query(query);
                            return operation::snap_to(
                                files::LIST,
                                operation::RelativeOffset::START,
                            );
                        }
                    }
                    Action::FilesClose(session) => {
                        if panel
                            .files
                            .as_ref()
                            .is_some_and(|f| f.session == session && !f.editing())
                        {
                            panel.files = None;
                            return operation::focus(panel.owner.clone());
                        }
                    }
                    Action::FileNote(token, event) => return panel.file_note(&token, event),
                    Action::FileBatch(token, batch) => return panel.file_batch(&token, batch),
                    Action::FileEntry(token, command) => match panel.file_action(&token, command) {
                        files::Outcome::Ignore
                        | files::Outcome::Selected
                        | files::Outcome::Located => {}
                        files::Outcome::FocusDraft => return operation::focus(panel.owner.clone()),
                        files::Outcome::Preview(root, path) => {
                            return self.preview_codex_path(Path::new(&root), &path);
                        }
                    },
                    Action::Read(scope, anchor) => panel.read(&scope, anchor),
                    Action::HistoryFilter(query) => panel.history_filter = query,
                    Action::Connect | Action::Reconnect
                        if !panel.connected() || matches!(other, Action::Reconnect) =>
                    {
                        panel.client = None;
                        panel.root = panel.root.trim().to_owned();
                        match Client::launch(Path::new(&panel.root)) {
                            Ok(c) => {
                                panel.apply_snapshot(c.snapshot());
                                panel.client = Some(c);
                                panel.error = None;
                                panel.expanded.clear();
                                panel.history = false;
                                if let Some(id) = panel.composer_focus() {
                                    return self.focus_codex_input(id);
                                }
                            }
                            Err(e) => {
                                panel.apply_snapshot(Arc::default());
                                panel.error = Some(e);
                                return self.focus_codex_input(PROJECT_INPUT);
                            }
                        }
                    }
                    Action::Disconnect => {
                        panel.client = None;
                        panel.apply_snapshot(Arc::default());
                        panel.expanded.clear();
                        panel.error = None;
                        panel.history = false;
                        return self.focus_codex_input(PROJECT_INPUT);
                    }
                    Action::Find
                        if panel.connected() && !panel.history && panel.image_path.is_none() =>
                    {
                        panel.navigation.directory = false;
                        panel.files = None;
                        panel.search.get_or_insert_with(ConversationSearch::default);
                        return operation::focus(SEARCH_INPUT);
                    }
                    Action::FindText(owner, query) if owner == panel.owner => {
                        if let Some(search) = &mut panel.search {
                            search.set_query(query, &panel.state.entries);
                            return operation::snap_to(
                                MATCH_VIEW,
                                operation::RelativeOffset::START,
                            );
                        }
                    }
                    Action::FindScope(owner, scope) if owner == panel.owner && !panel.history => {
                        if let Some(search) = &mut panel.search {
                            search.set_scope(scope, &panel.state.entries);
                            return Task::batch([
                                crate::find_focus::refocus(SEARCH_INPUT),
                                operation::snap_to(MATCH_VIEW, operation::RelativeOffset::START),
                            ]);
                        }
                    }
                    Action::FindReveal(token) => {
                        if let Some(token) = token {
                            panel.reveal_hit(&token);
                        }
                    }
                    Action::FindStep(previous) => {
                        if let Some(search) = &mut panel.search {
                            search.step(previous);
                            return operation::snap_to(
                                MATCH_VIEW,
                                operation::RelativeOffset::START,
                            );
                        }
                    }
                    Action::FindClose => {
                        panel.search = None;
                        return operation::focus(panel.owner.clone());
                    }
                    Action::Edit(owner, a) if owner == panel.owner => panel.edit_draft(a),
                    Action::DraftSelection { owner, turn, cut } => {
                        if let Some(selection) = panel.draft_selection(&owner, &turn, cut) {
                            return iced::clipboard::write(selection);
                        }
                    }
                    Action::AddToDraft(owner, id, shown) => {
                        if panel.add_to_draft(&owner, id, &shown) {
                            return operation::focus(panel.owner.clone());
                        }
                    }
                    Action::QuoteCode(owner, id, index, shown) => {
                        if panel.quote_code(&owner, id, index, &shown) {
                            return operation::focus(panel.owner.clone());
                        }
                    }
                    Action::ImagePicker(owner) if owner == panel.owner && panel.files.is_none() => {
                        panel.navigation.directory = false;
                        if panel.image_path.take().is_none() {
                            panel.image_path = Some(String::new());
                            return operation::focus(IMAGE_INPUT);
                        }
                    }
                    Action::ImagePath(owner, path)
                        if owner == panel.owner && panel.image_path.is_some() =>
                    {
                        panel.image_path = Some(path);
                    }
                    Action::Attach(owner) if owner == panel.owner => {
                        panel.error = panel.attach().err();
                    }
                    Action::PasteStart(owner, turn)
                        if owner == panel.owner && turn == panel.turn =>
                    {
                        panel.paste_fallback = true;
                    }
                    #[cfg(target_os = "linux")]
                    Action::PasteFallback(owner, turn)
                        if owner == panel.owner
                            && turn == panel.turn
                            && std::mem::take(&mut panel.paste_fallback)
                            && panel.reading_image.as_ref() != Some(&owner) =>
                    {
                        panel.reading_image = Some(owner.clone());
                        return Task::perform(
                            async {
                                tokio::task::spawn_blocking(PastedImage::read_clipboard)
                                    .await
                                    .map_err(|e| e.to_string())?
                            },
                            move |result| {
                                Message::Codex(Action::ClipboardImage(
                                    owner.clone(),
                                    turn.clone(),
                                    result,
                                ))
                            },
                        );
                    }
                    Action::ClipboardImage(owner, turn, result)
                        if panel.reading_image.as_ref() == Some(&owner) =>
                    {
                        panel.reading_image = None;
                        if owner == panel.owner && turn == panel.turn && !panel.switching {
                            match result {
                                Ok(Some(image)) => {
                                    panel.error = Attachment::paste_into(
                                        &mut panel.draft.active.images,
                                        image,
                                    )
                                    .err();
                                    if panel.error.is_none() {
                                        // Retire any submit queued before the image became visible.
                                        panel.turn = Id::unique();
                                    }
                                }
                                Ok(None) => {}
                                Err(e) => panel.error = Some(e),
                            }
                        }
                    }
                    Action::ChoosePermission(owner, revision, mode)
                        if owner == panel.owner
                            && revision == panel.state.revision
                            && !panel.switching
                            && panel.pending.is_none() =>
                    {
                        panel.confirm_full = None;
                        if let Some(client) = &panel.client {
                            if mode == Permission::Full {
                                panel.confirm_full = Some(revision);
                            } else {
                                panel.error = client.set_permission(mode).err();
                            }
                        }
                    }
                    Action::ConfirmFull(owner, revision, allow)
                        if owner == panel.owner && panel.confirm_full == Some(revision) =>
                    {
                        panel.confirm_full = None;
                        if let Some(client) = &panel.client {
                            if allow && !panel.switching && client.snapshot().revision == revision {
                                panel.error = client.set_permission(Permission::Full).err();
                            }
                        }
                    }
                    Action::RemoveImage(owner, index)
                        if owner == panel.owner && index < panel.draft.active.images.len() =>
                    {
                        panel.draft.active.images.remove(index);
                        if panel.draft.composer_empty() {
                            panel.draft.active.unconfirmed = false;
                        }
                        panel.owner = Id::unique();
                        panel.error = None;
                    }
                    Action::Send(owner, turn) => panel.error = panel.send(owner, turn, false).err(),
                    Action::Steer(request) => panel.steer(request),
                    Action::Recover(owner) if owner == panel.owner && panel.can_switch_draft() => {
                        if panel.draft.switch() {
                            panel.owner = Id::unique();
                            return operation::focus(panel.owner.clone());
                        }
                    }
                    Action::SubmitShortcut(request) => {
                        if let Some((owner, turn)) = request {
                            panel.error = panel.send(owner, turn, true).err();
                        }
                    }
                    Action::Expand(id) => {
                        if let Some(search) =
                            panel.search.as_mut().filter(|s| s.current() == Some(id))
                        {
                            search.collapsed = !search.collapsed;
                        } else if !panel.expanded.insert(id) {
                            panel.expanded.remove(&id);
                        }
                    }
                    Action::Preview(scope, id, path) => {
                        panel.refresh();
                        if !panel.switching
                            && scope == panel.navigation.scope
                            && id != 0
                            && panel
                                .state
                                .entries
                                .iter()
                                .any(|e| e.id == id && e.paths.contains(&path))
                        {
                            let root = panel.state.root.clone();
                            return self.preview_codex_path(Path::new(&root), &path);
                        }
                    }
                    Action::History => {
                        panel.navigation.directory = false;
                        panel.files = None;
                        panel.history = !panel.history;
                    }
                    cmd => {
                        let cmd = match cmd {
                            Action::RetryHistory(owner, revision) => {
                                panel.refresh();
                                let Some(id) = panel.retry_thread(&owner, revision) else {
                                    return Task::none();
                                };
                                Action::Resume(id.to_owned())
                            }
                            Action::Resume(ref id) => {
                                panel.refresh();
                                if !panel.can_resume(id) {
                                    return Task::none();
                                }
                                cmd
                            }
                            _ => cmd,
                        };
                        let Some(c) = &panel.client else {
                            return Task::none();
                        };
                        if (panel.switching || panel.pending.is_some())
                            && !matches!(cmd, Action::Stop(_) | Action::Decide(..))
                        {
                            return Task::none();
                        }
                        let result = match cmd {
                            Action::Stop(ref turn)
                                if *turn == panel.turn && panel.state.running =>
                            {
                                c.interrupt()
                            }
                            Action::Decide(t, b) => c.decide(t, b),
                            Action::New => c.new_thread(),
                            Action::Refresh => c.refresh_threads(),
                            Action::Older => c.load_older_turns(),
                            Action::Archive(ref id) if !panel.has_draft(id) => c.archive_thread(id),
                            Action::CycleModel => {
                                let models = &panel.state.models;
                                if models.is_empty() {
                                    Ok(())
                                } else {
                                    let idx = panel
                                        .state
                                        .selected_model
                                        .as_deref()
                                        .and_then(|id| models.iter().position(|m| m.id == id))
                                        .unwrap_or(0);
                                    let next = &models[(idx + 1) % models.len()];
                                    c.set_model(
                                        Some(next.id.clone()),
                                        next.default_effort
                                            .clone()
                                            .or_else(|| next.efforts.first().cloned()),
                                    )
                                }
                            }
                            Action::CycleEffort => {
                                let models = &panel.state.models;
                                let active = panel
                                    .state
                                    .selected_model
                                    .as_deref()
                                    .and_then(|id| models.iter().find(|m| m.id == id))
                                    .or_else(|| models.first());
                                if let Some(model) = active.filter(|m| !m.efforts.is_empty()) {
                                    let idx = panel
                                        .state
                                        .selected_effort
                                        .as_deref()
                                        .and_then(|e| model.efforts.iter().position(|c| c == e))
                                        .unwrap_or(0);
                                    let next = &model.efforts[(idx + 1) % model.efforts.len()];
                                    c.set_model(Some(model.id.clone()), Some(next.clone()))
                                } else {
                                    Ok(())
                                }
                            }
                            Action::Resume(ref id) => c.resume(id),
                            _ => return Task::none(),
                        };
                        if result.is_ok()
                            && matches!(cmd, Action::Resume(_) | Action::New | Action::Archive(_))
                        {
                            panel.review_request(&cmd);
                            panel.switching = true;
                            panel.switch_focus =
                                focus::Destination::requested(&panel.state.root, &cmd);
                        }
                        if result.is_ok() && matches!(cmd, Action::Stop(_)) {
                            panel.steering = steering::State::Stopping;
                        }
                        panel.error = result.err();
                        if !matches!(
                            cmd,
                            Action::Refresh
                                | Action::Archive(_)
                                | Action::CycleModel
                                | Action::CycleEffort
                        ) {
                            panel.history = false;
                        }
                        panel.refresh();
                        if let Some(id) = panel.take_switch_focus() {
                            return self.focus_codex_input(id);
                        }
                    }
                }
            }
        }
        Task::none()
    }

    pub(crate) fn codex_reader_view<'a>(
        &'a self,
        sess: &'a Session,
        terminal: Element<'a, Message>,
    ) -> Element<'a, Message> {
        let r = &sess.codex_reader;
        let Some(epoch) = r.scope else {
            return terminal;
        };
        let shown = r.shown();
        let width = sess.terminal.vt.screen.grid.cols() as f32 * self.metrics.cell_w;
        if !r.pane_ready(&sess.terminal, width, sess.cursor.0) {
            return terminal;
        }
        let id = sess.id;
        let toggle = control(
            if r.raw {
                "Codex 对话"
            } else {
                "原始终端"
            },
            Action::Raw(id, epoch),
        );
        let overlay: Element<'_, Message> = if r.raw {
            container(toggle).align_right(Length::Fill).into()
        } else {
            let Some(card_height) = sess.codex_reader_height(self.metrics) else {
                return terminal;
            };
            let mut transcript = column![].spacing(9).padding([6, 12]).width(Length::Fill);
            for item in &shown.items {
                let mut paths = Vec::new();
                match item {
                    Item::User(q) => {
                        paths = conversation::links(q);
                        transcript = transcript.push(bubble(q, self.c_accent(), false));
                    }
                    Item::Assistant(body) => {
                        paths = conversation::links(body);
                        transcript = transcript.push(
                            text(prose(body, paths.iter().map(|p| &p.target)))
                                .size(15)
                                .wrapping(text::Wrapping::WordOrGlyph),
                        );
                    }
                    Item::Activity {
                        id: key,
                        summary,
                        details,
                    } => {
                        let open = r.expanded.contains(key);
                        transcript = transcript.push(activity(
                            summary,
                            || details.join("\n"),
                            open,
                            Action::Fold(id, epoch, *key),
                            false,
                        ));
                        if open {
                            paths = conversation::links(&details.join("\n"));
                        }
                    }
                }
                if !paths.is_empty() {
                    let mut chips = row![].spacing(6);
                    for p in paths.into_iter().take(12) {
                        chips = chips.push(file_button(
                            &p.target,
                            Action::File(id, epoch, p.target.clone()),
                        ));
                    }
                    transcript = transcript.push(chips.wrap());
                }
            }
            let head = row![
                text("Codex").size(16),
                (width >= 340.0 && shown.groups > 0).then(|| text(format!(
                    "{} 组活动",
                    shown.groups
                ))
                .size(12)
                .color(self.c_text_dim())),
                Space::new().width(Length::Fill),
                r.reading.as_ref().map(|(_, pinned)| control(
                    if pinned == &r.model {
                        "回到最新"
                    } else {
                        "有新内容 ↓"
                    },
                    Action::ReadCli(id, epoch, None),
                )),
                toggle
            ]
            .align_y(Alignment::Center)
            .spacing(8);
            let bg = self.c_panel();
            let card = container(
                column![
                    head,
                    Element::new(Transcript {
                        content: scrollable(transcript).height(Length::Fill).into(),
                        position: Position::Cli(id, epoch, r.reading.as_ref().map(|(y, _)| *y)),
                    })
                ]
                .spacing(8),
            )
            .style(move |_| container::Style {
                background: Some(bg.into()),
                border: iced::border::rounded(8),
                ..Default::default()
            })
            .padding(10)
            .width(Length::Fill)
            .height(Length::Fixed(card_height));
            column![opaque(card), Space::new().height(Length::Fill)]
                .height(Length::Fill)
                .into()
        };
        stack![terminal, overlay].into()
    }

    pub(crate) fn codex_ide_view<'a>(&'a self, p: &'a Panel) -> Element<'a, Message> {
        if let Some(token) = &p.close_confirmation {
            let prompt = column![
                text("丢弃草稿并返回终端？").size(20),
                text("关闭 Codex IDE 会清除本面板所有项目和对话的草稿、批注、附件及待恢复消息。已经提交的消息可能已送达。")
                    .size(14).wrapping(text::Wrapping::WordOrGlyph),
                row![
                    control("取消  Esc", Action::CancelClose),
                    control("丢弃并返回终端", Action::DiscardAndClose(token.clone())).style(button::danger),
                ].spacing(10)
            ].spacing(16).max_width(470);
            return container(
                container(crate::widget_identity_scope::scope_key(
                    token.clone(),
                    prompt,
                ))
                .padding(24)
                .style(container::rounded_box),
            )
            .center(Length::Fill)
            .into();
        }
        let state = &p.state;
        let idle = state.ready
            && !state.running
            && state.approval.is_none()
            && !p.switching
            && p.pending.is_none();
        let disconnected = p.connected() && !state.ready && !state.running && state.error.is_some();
        let bg = self.c_panel();
        let light = (0.299 * bg.r + 0.587 * bg.g + 0.114 * bg.b) > 0.55;
        let base_fg = if light {
            Color::from_rgb8(30, 41, 59)
        } else {
            Color::from_rgb8(226, 232, 240)
        };
        // The sidebar and inspector can leave a narrow conversation pane
        // inside a wide window. Wrap whole controls before their labels fold.
        let pane = self.reference_layout().center;
        let pane_width = pane.width;
        let compact = pane_width < 620.0 || pane.height < 545.0;
        let review_first = state.approval.is_some() && compact;
        let mut header = row![].align_y(Alignment::Center).spacing(6);
        if p.connected() {
            if !state.models.is_empty() {
                let active_model = state
                    .selected_model
                    .as_deref()
                    .and_then(|id| state.models.iter().find(|m| m.id == id))
                    .unwrap_or(&state.models[0]);
                let model = jterm_core::review_input::safe_inline_display(
                    &active_model.label,
                    if compact { 22 } else { 80 },
                );
                header = header.push(
                    control(format!("模型: {model}"), Action::CycleModel)
                        .on_press_maybe(idle.then_some(Message::Codex(Action::CycleModel))),
                );
                if !active_model.efforts.is_empty() {
                    let active_effort = state
                        .selected_effort
                        .as_deref()
                        .filter(|e| active_model.efforts.iter().any(|c| c == e))
                        .or(active_model.default_effort.as_deref())
                        .unwrap_or(&active_model.efforts[0]);
                    let active_effort =
                        jterm_core::review_input::safe_inline_display(active_effort, 20);
                    header = header.push(
                        control(format!("推理: {active_effort}"), Action::CycleEffort)
                            .on_press_maybe(idle.then_some(Message::Codex(Action::CycleEffort))),
                    );
                }
            }
            if idle {
                let permission = pick_list(
                    Permission::ALL.map(Permission::label),
                    Some(state.permission.label()),
                    move |label| {
                        let mode = Permission::ALL
                            .into_iter()
                            .find(|mode| mode.label() == label)
                            .unwrap_or_default();
                        Message::Codex(Action::ChoosePermission(
                            p.owner.clone(),
                            state.revision,
                            mode,
                        ))
                    },
                )
                .text_size(13)
                .padding([6, 8]);
                header = header.push(permission);
            } else {
                header = header.push(text(state.permission.label()).size(13));
            }
            let history_btn = control("历史", Action::History).style(if p.history {
                button::primary
            } else {
                button::secondary
            });
            header = header
                .push(
                    control("刷新", Action::Refresh)
                        .on_press_maybe(idle.then_some(Message::Codex(Action::Refresh))),
                )
                .push(
                    control("新对话", Action::New)
                        .on_press_maybe(idle.then_some(Message::Codex(Action::New))),
                )
                .push(history_btn);
            if disconnected {
                header = header.push(control("重连", Action::Reconnect).style(button::primary));
            }
            header = header.push(control("断开", Action::Disconnect));
        }
        header = header.push(control("返回终端", Action::Close));
        let header: Element<'_, Message> = if p.connected() && pane_width < 620.0 {
            header.wrap().into()
        } else {
            row![
                text("Codex IDE").size(19),
                Space::new().width(Length::Fill),
                header.wrap(),
            ]
            .align_y(Alignment::Center)
            .spacing(6)
            .into()
        };
        let mut main = column![header]
            .spacing(if compact { 6 } else { 12 })
            .width(Length::Fill)
            .height(Length::Fill);
        if let Some(revision) = p.confirm_full {
            main = main.push(column![
                text("完全访问允许读写项目外文件、联网并执行命令，无需逐次批准。切换对话后恢复工作区权限。").size(14).style(text::danger),
                row![
                    control("取消",Action::ConfirmFull(p.owner.clone(),revision,false)),
                    control("允许本对话完全访问",Action::ConfirmFull(p.owner.clone(),revision,true)).style(button::danger)
                ].spacing(8)
            ].spacing(6));
        }
        let retry = p
            .retry_thread(&p.owner, state.revision)
            .map(|_| Action::RetryHistory(p.owner.clone(), state.revision));
        if let Some(err) = p.error.as_ref().or(state.error.as_ref()) {
            let message = container(scrollable(
                text(err)
                    .size(13)
                    .style(text::danger)
                    .wrapping(text::Wrapping::WordOrGlyph),
            ))
            .max_height(if compact { 34 } else { 64 });
            main = if let Some(action) = retry.clone() {
                main.push(
                    row![message.width(Length::Fill), p.retry_button(action)]
                        .spacing(8)
                        .align_y(Alignment::Center),
                )
            } else {
                main.push(message)
            };
        }
        if !p.connected() {
            main = main.push(
                container(
                    column![
                        text("连接本地项目").size(22),
                        text("使用本机 Codex CLI 的登录状态。Codex 可以修改工作区文件，需审批的操作将单独询问。").size(14),
                        p.project_input(),
                        control("启动 Codex App Server", Action::Connect).style(button::primary),
                        text("workspace-write   ·   on-request   ·   Enter 启动")
                            .size(12)
                            .color(self.c_text_dim())
                    ]
                    .spacing(15)
                    .max_width(540),
                )
                .center(Length::Fill),
            );
        } else {
            let composing = state.approval.is_none() && (state.running || p.pending.is_some());
            let hint = if composing && !compact {
                "  ·  可继续编辑草稿，不会自动发送"
            } else {
                ""
            };
            let status = text(format!("{}{hint}  ·  {}", state.status, state.root))
                .wrapping(text::Wrapping::None)
                .size(13)
                .color(self.c_text_dim());
            let mut status_row = row![container(status).clip(true).width(Length::Fill)]
                .align_y(Alignment::Center)
                .spacing(8);
            if let Some(summary) = &state.token_summary {
                status_row = status_row.push(text(summary).size(12).color(self.c_text_dim()));
            }
            if !review_first
                && !p.history
                && p.search.is_none()
                && p.files.is_none()
                && p.image_path.is_none()
            {
                let navigation = &p.navigation;
                let latest = Action::Read(navigation.scope.clone(), None);
                let count = questions(&state.entries).count();
                let directory = button(text(format!("提问目录 · {count}")).size(13))
                    .padding([6, 9])
                    .style(if navigation.directory {
                        button::primary
                    } else {
                        button::secondary
                    })
                    .on_press_maybe(
                        (count > 0)
                            .then(|| Message::Codex(Action::Questions(navigation.scope.clone()))),
                    );
                let question = |label, previous| {
                    let target = navigation.question(&state.entries, previous);
                    button(text(label).size(13))
                        .padding([6, 9])
                        .style(button::secondary)
                        .on_press_maybe(target.map(|id| navigation.jump(id)))
                };
                let controls = row![
                    directory,
                    question("上一问", true),
                    question("下一问", false),
                    control(
                        if navigation.unread {
                            "有新消息 · 回到最新"
                        } else {
                            "回到最新"
                        },
                        latest.clone()
                    )
                    .style(if navigation.unread {
                        button::primary
                    } else {
                        button::secondary
                    })
                    .on_press_maybe(
                        navigation
                            .anchor
                            .is_some()
                            .then_some(Message::Codex(latest))
                    ),
                    control(
                        files::button_label(p.file_picks.len(), p.file_notes.len()),
                        Action::Files(navigation.scope.clone())
                    ),
                    control("查找对话  Ctrl+F", Action::Find),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .wrap();
                main = if pane_width < 860.0 || state.token_summary.is_some() && pane_width < 1060.0
                {
                    main.push(status_row).push(controls)
                } else {
                    main.push(status_row.push(controls))
                };
            } else {
                main = main.push(status_row);
            }
            if let Some(caption) = progress_caption(state) {
                main = main.push(p.progress_view(caption, compact));
            }
            // Keep the transcript and composer in stable widget positions
            // as search, reasoning and plan controls appear and disappear.
            let gap = if compact { 6 } else { 10 };
            let mut top = main.height(Length::Shrink);
            if let Some(search) = p.search.as_ref().filter(|_| {
                !review_first && !p.history && p.files.is_none() && !p.navigation.directory
            }) {
                top = column![
                    top,
                    search.toolbar(
                        &p.owner,
                        &state.entries,
                        pane_width,
                        p.image_path.is_none()
                            && !self.config_panel_open
                            && !self.palette.is_open
                            && !self.help_open,
                    )
                ]
                .spacing(gap);
            }
            main = column![top]
                .spacing(gap)
                .width(Length::Fill)
                .height(Length::Fill);
            if review_first {
                // Preserve the reading anchor and all filters while the
                // approval owns the available scrolling space.
            } else if p.history {
                let mut list = column![row![
                    text("最近的项目对话").size(14),
                    Space::new().width(Length::Fill),
                    iced::widget::tooltip(
                        text_input("标题或 ID · @review · @draft", &p.history_filter)
                            .on_input(|s| Message::Codex(Action::HistoryFilter(s)))
                            .size(13)
                            .width(Length::Fixed(220.0))
                            .padding(6),
                        text("@draft 草稿 · @review 审查 · @work 任一标记 · @both 两种标记")
                            .size(12),
                        iced::widget::tooltip::Position::Bottom,
                    )
                    .style(container::rounded_box),
                ]
                .align_y(Alignment::Center)]
                .spacing(6);
                let visible = p.matching_threads();
                if visible.is_empty() {
                    list = list.push(
                        text(if state.threads.is_empty() {
                            "当前项目暂无历史对话。"
                        } else {
                            "没有匹配的历史对话。"
                        })
                        .size(13)
                        .color(self.c_text_dim()),
                    );
                } else {
                    for t in visible {
                        list = list.push(p.history_row(t, idle, retry.as_ref()));
                    }
                }
                main = main.push(scrollable(list).height(Length::Fill));
            } else if let Some(files) = p.files.as_ref().filter(|f| !f.reviewing()) {
                main = main.push(files.view(p, pane_width < 780.0));
            } else if p.navigation.directory {
                main = main.push(p.navigation.directory_view(state, idle));
            } else {
                let filtering = p.search.as_ref().filter(|s| !s.query.trim().is_empty());
                let mut transcript = column![].spacing(12).padding([6, 10]).width(Length::Fill);
                if state.has_more_turns {
                    transcript = transcript.push(
                        container(
                            control("加载更早的对话记录", Action::Older)
                                .on_press_maybe(idle.then_some(Message::Codex(Action::Older))),
                        )
                        .center_x(Length::Fill),
                    );
                }
                if filtering.is_some_and(|search| search.hits.is_empty()) {
                    transcript = transcript.push(text("已加载的消息中没有匹配项。").size(14));
                } else if state.entries.is_empty() {
                    transcript = transcript.push(
                        text("在这个项目中开始对话，或从历史记录继续（Ctrl+Enter 发送 · Esc 中断/返回）。")
                            .size(15),
                    );
                }
                for (e, cache) in state.entries.iter().zip(&p.replies) {
                    if let Some(search) = filtering {
                        if search.current() != Some(e.id) {
                            continue;
                        }
                        if let Some(excerpt) = search.excerpt(e) {
                            transcript = transcript.push(excerpt);
                        }
                    }
                    let expanded =
                        filtering.map_or_else(|| p.expanded.contains(&e.id), |s| !s.collapsed);
                    let add_to_draft = p.draft_action(e).map(|label| {
                        crate::widget_identity_scope::scope_key(
                            (p.owner.clone(), e.id),
                            button(text(label).size(13))
                                .padding([6, 10])
                                .style(button::text)
                                .on_press_with(move || {
                                    Message::Codex(Action::AddToDraft(
                                        p.owner.clone(),
                                        e.id,
                                        e.text.clone(),
                                    ))
                                }),
                        )
                    });
                    let block: Element<'_, Message> = match e.kind.as_str() {
                        "status" if e.item_type == "unconfirmedInput" => {
                            unconfirmed::view(e, &p.navigation.scope)
                        }
                        "user" => row![
                            bubble(
                                &e.text,
                                self.c_accent(),
                                filtering.is_none() && p.navigation.selected(e.id),
                            ),
                            add_to_draft
                        ]
                        .align_y(Alignment::Center)
                        .into(),
                        "activity" => activity(
                            &e.text,
                            || e.details.clone(),
                            expanded,
                            Action::Expand(e.id),
                            true,
                        ),
                        _ => {
                            let label = if e.item_type == "plan" {
                                "Codex · 计划"
                            } else {
                                "Codex"
                            };
                            let draft = add_to_draft.as_ref().map(|_| &p.owner);
                            column![
                                row![
                                    text(label).size(12).color(self.c_text_dim()),
                                    Space::new().width(Length::Fill),
                                    add_to_draft,
                                    control("复制", Action::Copy(e.text.clone()))
                                        .style(button::text),
                                ]
                                .align_y(Alignment::Center),
                                markdown_view(e, cache, draft, base_fg, self.c_text_dim(), light),
                            ]
                            .spacing(4)
                            .into()
                        }
                    };
                    // One column child per entry, including any wrapped file links.
                    let mut message = column![block].spacing(12).width(Length::Fill);
                    if e.id != 0 && !e.paths.is_empty() && (e.kind != "activity" || expanded) {
                        let mut chips = row![].spacing(6);
                        let mut visible = false;
                        for path in &e.paths {
                            if crate::file_preview::codex_project_reference(
                                Path::new(&state.root),
                                path,
                            )
                            .is_none()
                            {
                                continue;
                            }
                            let scope = p.navigation.scope.clone();
                            chips = chips.push(crate::widget_identity_scope::scope_key(
                                (scope.clone(), e.id, path.clone()),
                                file_button(path, Action::Preview(scope, e.id, path.clone())),
                            ));
                            visible = true;
                        }
                        if visible {
                            message = message.push(chips.wrap());
                        }
                    }
                    transcript = transcript.push(message);
                }
                main = if filtering.is_some() {
                    main.push(container(
                        scrollable(transcript).id(MATCH_VIEW).height(Length::Fill),
                    ))
                } else {
                    let transcript = crate::widget_identity_scope::scope_key(
                        p.navigation.scope.clone(),
                        Element::new(Transcript {
                            content: scrollable(transcript).height(Length::Fill).into(),
                            position: Position::Project(&p.navigation, state),
                        }),
                    );
                    main.push(if let Some(files) = &p.files {
                        files.review_view(p, transcript, gap)
                    } else {
                        transcript
                    })
                };
            }
            if let Some(approval) = &state.approval {
                let pending = state.approvals_pending.max(1);
                let heading = if pending > 1 {
                    format!("Codex 请求批准 · 1 / {pending}")
                } else {
                    "Codex 请求批准".into()
                };
                let decisions = row![
                    control("停止回合", Action::Stop(p.turn.clone())).style(button::danger),
                    Space::new().width(Length::Fill),
                    control("拒绝", Action::Decide(approval.token, false)),
                    control("仅允许这一次", Action::Decide(approval.token, true))
                        .style(button::primary)
                ]
                .spacing(8);
                let decisions: Element<'_, Message> = if pane_width < 325. {
                    decisions.wrap().into()
                } else {
                    decisions.into()
                };
                // A press on the previous approval must not be released on
                // this one, even when the two cards have identical shapes.
                main = main.push(crate::widget_identity_scope::scope_key(
                    (p.owner.clone(), approval.token),
                    container(
                        column![
                            text(heading).size(16),
                            scrollable(diff_or_mono_block(format_approval(approval))).height(
                                if review_first {
                                    Length::Fill
                                } else {
                                    Length::Fixed(130.0)
                                }
                            ),
                            decisions
                        ]
                        .spacing(7),
                    )
                    .padding(12)
                    .style(container::rounded_box),
                ));
            } else {
                let image_count = p.draft.active.images.len();
                // Keep the editor at the same child index while a recovery
                // notice, image list or picker appears above a live draft.
                let saved = p.draft.saved.len();
                let mut extras = column![].spacing(6);
                if saved > 0 || p.draft.active.unconfirmed {
                    let notice = match (p.draft.active.unconfirmed, saved) {
                        (true, 0) => "此消息未确认送达，重发前请核对记录。".to_owned(),
                        (true, _) => format!("此消息未确认送达，请先核对 · 另有 {saved} 份暂存"),
                        _ => format!("{saved} 份暂存草稿 · 发送前请核对记录"),
                    };
                    let mut bar = row![text(notice).size(12).width(Length::Fill)]
                        .align_y(Alignment::Center)
                        .spacing(8);
                    if saved > 0 {
                        let label = if p.draft.composer_empty() {
                            "恢复消息"
                        } else {
                            "切换暂存草稿"
                        };
                        bar = bar.push(crate::widget_identity_scope::scope_key(
                            (p.owner.clone(), saved),
                            control(label, Action::Recover(p.owner.clone())).on_press_maybe(
                                p.can_switch_draft()
                                    .then_some(Message::Codex(Action::Recover(p.owner.clone()))),
                            ),
                        ));
                    }
                    extras = extras.push(bar);
                }
                if image_count > 0 {
                    let mut images = column![].spacing(3);
                    for (index, item) in p.draft.active.images.iter().enumerate() {
                        let label = match item {
                            Attachment::Pasted(image) => image.label(),
                            Attachment::File(image) => image.path.as_str(),
                        };
                        images = images.push(
                            row![
                                text(label)
                                    .size(12)
                                    .width(Length::Fill)
                                    .wrapping(text::Wrapping::WordOrGlyph),
                                control("移除", Action::RemoveImage(p.owner.clone(), index))
                            ]
                            .align_y(Alignment::Center)
                            .spacing(6),
                        );
                    }
                    extras = extras.push(
                        scrollable(images).height(Length::Fixed(40.0 * image_count.min(2) as f32)),
                    );
                }
                if let Some(path) = &p.image_path {
                    extras = extras.push(
                        column![
                            text("确认添加会检查本地图片（每张 ≤ 2 MiB）。点击发送后，Codex 将按路径读取图片。").size(12),
                            row![
                                text_input("当前项目内的 PNG、JPEG、WebP 或 GIF 路径", path)
                                    .id(IMAGE_INPUT)
                                    .padding(7)
                                    .size(14)
                                    .on_input(move |path| Message::Codex(Action::ImagePath(p.owner.clone(), path))),
                                control("确认添加", Action::Attach(p.owner.clone())),
                                control("取消", Action::ImagePicker(p.owner.clone())),
                            ].spacing(6).align_y(Alignment::Center)
                        ].spacing(4)
                    );
                }
                main = main.push(extras);
                let action = if state.running {
                    control("停止", Action::Stop(p.turn.clone())).style(button::danger)
                } else {
                    let label = if p.pending.is_some() {
                        "确认中…".into()
                    } else if image_count == 0 {
                        "发送".into()
                    } else {
                        format!("发送含 {image_count} 张图")
                    };
                    button(text(label).size(14))
                        .padding([8, 16])
                        .style(button::primary)
                        .on_press_maybe(p.can_send().then_some(Message::Codex(Action::Send(
                            p.owner.clone(),
                            p.turn.clone(),
                        ))))
                };
                let mut actions = column![].spacing(6);
                if image_count < MAX_IMAGES
                    && !p.history
                    && p.files.is_none()
                    && p.image_path.is_none()
                {
                    actions = actions.push(control("+ 图片", Action::ImagePicker(p.owner.clone())));
                }
                if state.running && !p.history && p.files.is_none() {
                    actions = actions.push(p.steer_button());
                }
                actions = actions.push(crate::widget_identity_scope::scope_key(
                    (p.turn.clone(), state.running),
                    action,
                ));
                main = main.push(crate::widget_identity_scope::scope_key(
                    p.owner.clone(),
                    row![p.composer_editor(composing, image_count), actions]
                        .spacing(10)
                        .align_y(Alignment::End),
                ));
            }
        }
        container(main)
            .padding(18)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_reader_requires_interactive_codex_identity() {
        use crate::immersive_command::{codex_argv, codex_command};
        for command in [
            "codex",
            "/opt/cli/codex resume foo",
            "npx @openai/codex --no-alt-screen",
        ] {
            assert!(codex_command(command), "{command}");
        }
        for command in [
            "echo codex",
            "claude",
            "codex exec --json",
            "codex app-server",
            "cat report.md",
        ] {
            assert!(!codex_command(command), "{command}");
        }
        assert!(codex_argv(&["codex".into(), "resume".into(), "id".into()]));
    }

    #[test]
    fn cli_commands_pickers_and_reverse_search_keep_their_native_focus() {
        for prompt in [
            "› /model   choose model\n  /permissions\n  /keymap\n  /vim\n\n› /\n  gpt-5.4",
            "  /model\n› /permissions   choose permissions\n\n› /per",
            "  enter/tab insert · esc close · ↑/↓ select\n\n› compare @Cargo",
            "  enter/tab insert · es…\n\n› @",
            "› /model  choose what model and reasoning\n  effort to use\n\n› /mo",
            "Select Model and Effort\n› 1. GPT-5.4\n  2. GPT-5.3\n  enter select · esc back",
            "  enter select · esc back",
            "› Ask anything\n  gpt-5.4\n  reverse-i-search: text",
        ] {
            assert!(Reader::native_prompt(prompt), "{prompt}");
        }
        for draft in [
            "› /",
            "› /model",
            "› @",
            "› compare @Cargo",
            "› 1. Explain this",
            "› /model\n  Model changed\n› check src/main.rs\n• Would you like to run this?\n›",
        ] {
            assert!(!Reader::native_prompt(draft), "{draft}");
        }
    }

    #[test]
    fn cli_scroll_pins_the_bounded_snapshot_and_resumes_at_the_bottom() {
        use crate::test_renderer::{software_renderer, HeadlessRenderer};
        let mut r = Reader::new(true);
        r.model = conversation::project(&["› first".to_owned(), "• See src/main.rs".to_owned()]);
        let frame = |y, wheel| {
            let renderer = software_renderer();
            let mut view = Transcript::<HeadlessRenderer> {
                content: scrollable(Space::new().width(360).height(500))
                    .height(Length::Fill)
                    .into(),
                position: Position::Cli(7, Some(3), y),
            };
            let mut tree = Tree::new(view.content.as_widget());
            let bounds = Rectangle::with_size(Size::new(360.0, 150.0));
            let node = view.layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, bounds.size()),
            );
            let layout = Layout::new(&node);
            let mut messages = Vec::new();
            view.update(
                &mut tree,
                &Event::Mouse(mouse::Event::WheelScrolled {
                    delta: mouse::ScrollDelta::Pixels { x: 0.0, y: wheel },
                }),
                layout,
                mouse::Cursor::Available(iced::Point::new(35.0, 45.0)),
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut Shell::new(&mut messages),
                &bounds,
            );
            let [Message::Codex(Action::ReadCli(7, Some(3), offset))] = messages.as_slice() else {
                panic!("missing scoped reader scroll event");
            };
            *offset
        };
        let original = r.model.clone();
        r.read(frame(None, 42.0));
        assert_eq!(r.reading.as_ref().unwrap().0, 308.0);
        // All the original rows have now rotated out of the live tail.
        r.model = conversation::project(&["› second".to_owned(), "• See Cargo.toml".to_owned()]);
        r.read(frame(Some(308.0), 10.0));
        assert_eq!(r.shown(), &original);
        assert_ne!(r.shown(), &r.model);
        r.read(frame(Some(298.0), -60.0));
        assert!(r.reading.is_none());
        assert_eq!(r.shown(), &r.model);
    }

    #[test]
    fn reader_keeps_the_footer_and_a_guard_row_above_an_early_cursor() {
        let mut t = TerminalState::new(92, 30);
        t.set_inline_cli_launch(true);
        t.process_input(b"\x1b[30;1H");
        assert_eq!(Reader::first_native_row(&t), 30 - NATIVE_ROWS);
        t.process_input(b"\x1b[11;1H");
        assert_eq!(Reader::first_native_row(&t), 9);
        t.process_input(b"\x1b[1;1H");
        assert_eq!(Reader::first_native_row(&t), 0);
        t.process_input(b"\x1b[?25l");
        assert_eq!(Reader::first_native_row(&t), 30 - NATIVE_ROWS);
    }

    #[test]
    fn cli_path_logs_keep_all_native_rows_but_real_messages_can_still_be_pinned() {
        let mut t = TerminalState::new(92, 30);
        t.set_inline_cli_launch(true);
        for i in 0..300 {
            t.process_input(
                format!("ROW {i} 编译 ./src/路径/测试.rs:42:11 👩🏽‍💻tail e\u{301}\r\n").as_bytes(),
            );
        }
        let mut r = Reader::new(true);
        let start = Instant::now();
        let capture = |r: &mut Reader, t: &TerminalState, ms| {
            r.capture_with_clock(t, || start + Duration::from_millis(ms));
        };
        capture(&mut r, &t, 0);
        let ready = |r: &Reader, t: &TerminalState| r.pane_ready(t, 700.0, 29);
        assert!(r.model.items.is_empty());
        assert!(!ready(&r, &t));

        t.process_input("• See src/main.rs\r\n".as_bytes());
        t.process_input(b"\r\n".repeat(NATIVE_ROWS).as_slice());
        capture(&mut r, &t, 120);
        assert!(ready(&r, &t));
        assert_eq!(r.model.groups, 0);
        assert!(!r.pane_ready(&t, 239.0, 29));
        assert!(!r.pane_ready(&t, 700.0, 1));
        r.read(Some(42.0));
        for _ in 0..260 {
            t.process_input(b"log ./src/test.rs:42:11\r\n");
        }
        capture(&mut r, &t, 240);
        assert!(r.model.items.is_empty());
        assert!(ready(&r, &t));
        r.read(None);
        assert!(!ready(&r, &t));
    }

    #[test]
    fn cli_footer_echo_skips_reader_ticks_but_not_edits_or_native_prompts() {
        let mut t = TerminalState::new(92, 30);
        t.set_inline_cli_launch(true);
        t.process_input(
            "› check\r\n• Ran cargo check\r\n  └ success\r\n• See README.md".as_bytes(),
        );
        t.process_input(b"\x1b[24;1H");
        let mut r = Reader::new(true);
        let start = Instant::now();
        let capture = |r: &mut Reader, t: &TerminalState, ms| {
            r.capture_with_clock(t, || start + Duration::from_millis(ms));
        };
        capture(&mut r, &t, 0);
        assert_eq!(r.model.groups, 1);
        r.read(Some(32.0));
        let original = r.model.clone();

        t.process_input(b"draft");
        capture(&mut r, &t, 10);
        assert!(!r.dirty);
        capture(&mut r, &t, 120);
        assert_eq!(r.last, Some(start));
        assert_eq!(r.model, original);

        // Same-length edits can leave every row identity untouched.
        t.process_input(b"\x1b[3;5Hfailure\x1b[24;6H");
        capture(&mut r, &t, 130);
        assert_ne!(r.model, original);
        assert_eq!(r.shown(), &original);
        t.process_input(b"\x1b[3;5Hsuccess\x1b[24;6H");
        capture(&mut r, &t, 140);
        assert!(r.dirty);
        capture(&mut r, &t, 240);
        assert!(!r.dirty);
        assert_eq!(r.model, original);

        // A prompt wholly inside the excluded footer must bypass the cache.
        t.process_input(b"\x1b[26;1HWould you like to run this command?\x1b[24;6H");
        capture(&mut r, &t, 245);
        assert!(r.model.blocked);
        t.process_input(b"\x1b[26;1H\x1b[2K\x1b[24;6H");
        capture(&mut r, &t, 250);
        assert_eq!(r.model, original);
        assert_eq!(r.reading.as_ref().unwrap().0, 32.0);
    }

    #[test]
    fn unpinning_reconciles_expanded_groups_even_when_only_the_footer_changes() {
        let mut t = TerminalState::new(92, 30);
        t.set_inline_cli_launch(true);
        t.process_input("• Ran cargo check\r\n  └ success\x1b[24;1H".as_bytes());
        let mut r = Reader::new(true);
        let start = Instant::now();
        let capture = |r: &mut Reader, t: &TerminalState, ms| {
            r.capture_with_clock(t, || start + Duration::from_millis(ms));
        };
        let first_group = |model: &Conversation| {
            model.items.iter().find_map(|item| match item {
                Item::Activity { id, .. } => Some(*id),
                _ => None,
            })
        };
        capture(&mut r, &t, 0);
        let check = first_group(r.shown()).unwrap();
        r.expanded.insert(check);
        r.read(Some(32.0));
        t.process_input("\x1b[1;1H\x1b[2K• Ran cargo build\x1b[24;1H".as_bytes());
        capture(&mut r, &t, 120);
        assert_ne!(first_group(&r.model).unwrap(), check);
        assert_eq!(first_group(r.shown()), Some(check));
        assert!(r.expanded.contains(&check));

        r.read(None);
        t.process_input(b"draft");
        capture(&mut r, &t, 240);
        assert!(!r.expanded.contains(&check));
        // Returning to the live edge twice must not invalidate a fresh body.
        r.read(None);
        capture(&mut r, &t, 250);
        assert!(!r.dirty);

        t.process_input("\x1b[1;1H\x1b[2K• Ran cargo check\x1b[24;1H".as_bytes());
        capture(&mut r, &t, 360);
        assert_eq!(first_group(r.shown()), Some(check));
        assert!(!r.expanded.contains(&check));
    }

    #[test]
    fn fold_never_rewrites_a_row_and_approval_exposes_the_terminal() {
        let mut t = TerminalState::new(92, 30);
        t.set_inline_cli_launch(true);
        t.process_input(
            "› check\r\n• Ran cargo check\r\n  └ success\r\n• See [report](README.md)".as_bytes(),
        );
        t.process_input(b"\x1b[24;1H");
        let before = t.rows_text(0, 30, 2000);
        let mut r = Reader::new(true);
        r.capture(&t);
        assert_eq!(r.model.groups, 1);
        assert_eq!(t.rows_text(0, 30, 2000), before);
        r.read(Some(32.0));
        // Above both the native footer and the last 18 rows of the body.
        // The next refresh must expose it even within the normal 100ms throttle.
        t.process_input(b"\x1b[5;1HWould you like to run this command?\x1b[27;1H");
        r.capture(&t);
        assert!(r.model.items.is_empty());
        assert!(r.model.blocked);
        t.process_input(b"\x1b[5;1H\x1b[2K\x1b[24;1H");
        r.capture(&t);
        assert!(!r.model.blocked);
        assert_eq!(r.shown().groups, 1);
        assert_eq!(r.reading.as_ref().unwrap().0, 32.0);
        t.process_input("\x1b[20;1H› /model  choose model\x1b[24;1H› /".as_bytes());
        r.capture(&t);
        assert!(r.model.blocked);
        t.process_input(b"\x1b[20;1H\x1b[2K\x1b[24;4H");
        r.capture(&t);
        assert!(!r.model.blocked);
        t.set_inline_cli_launch(false);
        r.capture(&t);
        assert_eq!(r.scope, None);
        assert!(r.reading.is_none());
    }

    #[test]
    fn only_offered_references_are_shortened() {
        let raw = "查看 [代码](src/main.rs) 和 ![图](a.png) [site](https://host)";
        assert_eq!(
            prose(raw, ["src/main.rs", "a.png"]),
            "查看 代码 和 图 [site](https://host)"
        );
    }

    #[test]
    fn independent_panel_is_disconnected_until_confirmed() {
        let p = Panel::new("/project".to_owned());
        assert!(!p.connected());
        assert!(!p.can_submit_shortcut());
        assert!(p.state.entries.is_empty());
    }

    // Exercise the exact byte limit without shaping 128 KiB as one word.
    // Some fonts use a legacy kerning path with a u16 glyph counter.
    pub(super) fn sized_draft(bytes: usize) -> String {
        let line = "let value = lookup(key);\n";
        let mut draft = line.repeat((bytes - 1) / line.len());
        draft.push_str(&"x".repeat(bytes - draft.len()));
        draft
    }

    pub(super) fn entry(id: u64, kind: &str, text: &str) -> Entry {
        Entry {
            id,
            kind: kind.into(),
            text: text.into(),
            details: String::new(),
            paths: vec![],
            item_type: String::new(),
            status: String::new(),
        }
    }

    pub(super) fn snapshot(root: &str, thread: Option<&str>) -> Snapshot {
        Snapshot {
            root: root.into(),
            thread_id: thread.map(str::to_owned),
            ready: true,
            ..Snapshot::default()
        }
    }

    fn release_history_press(
        old: Element<'static, Message>,
        new: Element<'static, Message>,
        column: Option<usize>,
    ) -> Vec<Message> {
        let renderer = iced::Renderer::Secondary(crate::test_renderer::software_renderer());
        let bounds = Rectangle::with_size(Size::new(350.0, 80.0));
        let mut tree = Tree::new(old.as_widget());
        let mut messages = Vec::new();
        for (mut view, event) in [
            (old, mouse::Event::ButtonPressed(mouse::Button::Left)),
            (new, mouse::Event::ButtonReleased(mouse::Button::Left)),
        ] {
            tree.diff(view.as_widget());
            let node = view.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, bounds.size()),
            );
            let layout = Layout::new(&node);
            let target = column.map_or(layout, |index| layout.children().nth(index).unwrap());
            view.as_widget_mut().update(
                &mut tree,
                &Event::Mouse(event),
                layout,
                mouse::Cursor::Available(target.bounds().center()),
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut Shell::new(&mut messages),
                &bounds,
            );
        }
        messages
    }

    #[test]
    fn history_press_cannot_transfer_to_an_identically_named_thread_or_project() {
        let thread = |id: &str| Thread {
            id: id.into(),
            title: "相同标题".into(),
        };
        let panel = Panel::new("/project".into());
        let other = Panel::new("/other".into());
        for index in [0, 1] {
            for (target, id, expect_click) in [
                (&panel, "B", false),
                (&other, "A", false),
                (&panel, "A", true),
            ] {
                let old = panel.history_row(&thread("A"), true, None);
                let new = target.history_row(&thread(id), true, None);
                let messages = release_history_press(old, new, Some(index));
                if !expect_click {
                    assert!(messages.is_empty());
                } else if index == 0 {
                    assert!(
                        matches!(&messages[..], [Message::Codex(Action::Resume(id))] if id == "A")
                    );
                } else {
                    assert!(
                        matches!(&messages[..], [Message::Codex(Action::Archive(id))] if id == "A")
                    );
                }
            }
        }
    }

    #[test]
    fn retry_press_cannot_transfer_to_another_failed_snapshot() {
        let mut p = Panel::new("/project".into());
        let mut failed = snapshot("/project", Some("A"));
        failed.error = Some("first page failed".into());
        failed.threads = ["A", "B"]
            .into_iter()
            .map(|id| Thread {
                id: id.into(),
                title: "同名".into(),
            })
            .collect();
        let button = |p: &Panel| {
            assert!(p.retry_thread(&p.owner, p.state.revision).is_some());
            p.retry_button(Action::RetryHistory(p.owner.clone(), p.state.revision))
        };
        for (root, thread, revision) in [
            ("/project", "B", 0),
            ("/other", "A", 0),
            ("/project", "A", 1),
            ("/project", "A", 0),
        ] {
            p.apply_snapshot(Arc::new(failed.clone()));
            let old = button(&p);
            let mut next = failed.clone();
            next.root = root.into();
            next.thread_id = Some(thread.into());
            next.revision = revision;
            p.apply_snapshot(Arc::new(next));
            let messages = release_history_press(old, button(&p), None);
            if (root, thread, revision) == ("/project", "A", 0) {
                assert!(
                    matches!(&messages[..], [Message::Codex(Action::RetryHistory(owner, 0))] if owner == &p.owner)
                );
            } else {
                assert!(messages.is_empty());
            }
        }
    }

    #[test]
    fn native_scroll_keeps_the_reading_line_through_streaming_paging_and_rebuilds() {
        use crate::test_renderer::{software_renderer, HeadlessRenderer};

        // A fresh tree per frame also exercises restoring from the independent
        // search result or the list of project conversations.
        fn frame(p: &Panel, tail_height: f32, wheel: f32) -> f32 {
            let renderer = software_renderer();
            let mut column = iced::widget::column![].width(Length::Fill);
            if p.state.has_more_turns {
                column = column.push(Space::new().height(30));
            }
            for e in &p.state.entries {
                column =
                    column.push(Space::new().height(if e.id == 3 { tail_height } else { 100.0 }));
            }
            let mut view = Transcript::<HeadlessRenderer> {
                content: scrollable(column).height(Length::Fill).into(),
                position: Position::Project(&p.navigation, &p.state),
            };
            let mut tree = Tree::new(view.content.as_widget());
            let bounds = Rectangle::with_size(Size::new(360.0, 150.0));
            let node = view.layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, bounds.size()),
            );
            let layout = Layout::new(&node);
            let mut messages = Vec::new();
            view.update(
                &mut tree,
                &Event::Mouse(mouse::Event::WheelScrolled {
                    delta: mouse::ScrollDelta::Pixels { x: 0.0, y: wheel },
                }),
                layout,
                mouse::Cursor::Available(iced::Point::new(35.0, 45.0)),
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut Shell::new(&mut messages),
                &bounds,
            );
            let offset = view.offset(&mut tree, layout, &renderer);
            if wheel == 0.0 {
                assert!(messages.is_empty(), "rebuilding must not toggle follow");
            } else {
                assert_eq!(messages.len(), 1);
                assert!(matches!(
                    &messages[0],
                    Message::Codex(Action::Read(scope, anchor))
                        if *scope == p.navigation.scope
                            && *anchor == (wheel > 0.0).then_some(Anchor {id: 2, inset: 23.0})
                ));
            }
            offset
        }

        let mut p = Panel::new("/project".into());
        let mut s = snapshot("/project", Some("one"));
        s.has_more_turns = true;
        s.entries = vec![
            entry(1, "user", "a"),
            entry(2, "activity", "b"),
            entry(3, "assistant", "c"),
        ];
        p.apply_snapshot(Arc::new(s.clone()));
        assert_eq!(frame(&p, 100.0, 0.0), 180.0);
        assert_eq!(frame(&p, 100.0, 27.0), 153.0);
        let scope = p.navigation.scope.clone();
        p.read(&scope, Some(Anchor { id: 2, inset: 23.0 }));
        assert_eq!(frame(&p, 320.0, 0.0), 153.0);
        s.has_more_turns = false;
        s.entries.insert(0, entry(9, "user", "older"));
        p.apply_snapshot(Arc::new(s));
        assert_eq!(frame(&p, 320.0, 0.0), 223.0);
        assert_eq!(frame(&p, 320.0, -900.0), 470.0);
        p.read(&scope, None);
        assert_eq!(frame(&p, 400.0, 0.0), 550.0);
    }

    #[test]
    fn question_directory_uses_confirmed_order_and_native_clicks_at_compact_width() {
        let mut p = Panel::new("/project".into());
        let mut s = snapshot("/project", Some("one"));
        s.running = true;
        s.entries = vec![
            entry(9, "user", &"测试\n".repeat(90)),
            entry(2, "activity", "tool"),
            entry(3, "user", "  对话\r\n\t  2  "),
            entry(4, "assistant", "streaming"),
            entry(0, "user", "pending"),
        ];
        assert_eq!(
            questions(&s.entries).map(|e| e.id).collect::<Vec<_>>(),
            [9, 3]
        );
        assert_eq!(question_preview(&s.entries[2].text), "对话 2");
        assert_eq!(
            question_preview("A\u{202e}\u{200b}\u{1b}B"),
            "A\u{fffd}\u{fffd}\u{fffd}B"
        );
        assert_eq!(question_preview(" \t\n "), "（无文字提问）");
        assert_eq!(question_preview(&"问".repeat(200)), "问".repeat(64) + "…");
        p.apply_snapshot(Arc::new(s.clone()));
        p.draft.active.input = text_editor::Content::with_text("unsent");
        let scope = p.navigation.scope.clone();
        let _ = p.toggle_questions(&scope);
        assert!(p.navigation.directory);
        assert!(matches!(p.escape_action(), Action::Questions(_)));

        let renderer = iced::Renderer::Secondary(crate::test_renderer::software_renderer());
        let mut view = p.navigation.directory_view(&s, false);
        let mut tree = Tree::new(view.as_widget());
        let bounds = Rectangle::with_size(Size::new(280.0, 170.0));
        let node = view.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, bounds.size()),
        );
        let layout = Layout::new(&node);
        let list = layout.children().nth(1).unwrap().children().next().unwrap();
        let rows: Vec<_> = list.children().map(|row| row.bounds()).collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].height, rows[1].height);
        assert!(rows[0].height < 40.0);
        let mut messages = Vec::new();
        for event in [
            mouse::Event::ButtonPressed(mouse::Button::Left),
            mouse::Event::ButtonReleased(mouse::Button::Left),
        ] {
            view.as_widget_mut().update(
                &mut tree,
                &Event::Mouse(event),
                layout,
                mouse::Cursor::Available(rows[1].center()),
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut Shell::new(&mut messages),
                &bounds,
            );
        }
        let [Message::Codex(Action::Read(target_scope, anchor))] = &messages[..] else {
            panic!("expected a single navigation action");
        };
        p.read(target_scope, *anchor);
        assert!(p.navigation.selected(3));
        assert!(!p.navigation.directory);
        assert_eq!(p.draft.active.input.text(), "unsent");
        let _ = p.toggle_questions(&scope);
        s.entries.insert(0, entry(10, "user", "older"));
        s.entries[4].text.push('!');
        p.apply_snapshot(Arc::new(s.clone()));
        assert!(p.navigation.directory && p.navigation.selected(3) && p.navigation.unread);
        s.thread_id = Some("two".into());
        p.apply_snapshot(Arc::new(s));
        let _ = p.toggle_questions(&scope);
        p.read(target_scope, *anchor);
        assert!(!p.navigation.directory && p.navigation.anchor.is_none());
    }

    #[test]
    fn reuse_and_quote_preserve_selection_text_and_put_the_cursor_at_the_end() {
        let mut p = Panel::new("/project".into());
        let mut s = snapshot("/project", Some("one"));
        s.entries = vec![
            entry(1, "user", "  原文\n  第二行 "),
            entry(2, "assistant", "check\r\n\r代码\n"),
        ];
        s.entries[0].paths.push("old.png".into());
        s.running = true;
        p.apply_snapshot(Arc::new(s.clone()));
        p.draft.active.input = text_editor::Content::with_text("草稿 \n");
        p.draft.active.input.perform(text_editor::Action::SelectAll);
        let before = p.owner.clone();
        assert!(p.add_to_draft(&before, 1, &s.entries[0].text));
        assert_eq!(p.draft.active.input.text(), "草稿 \n\n  原文\n  第二行 ");
        assert!(p.draft.active.images.is_empty() && p.pending.is_none());
        assert_ne!(before, p.owner);
        assert!(!p.add_to_draft(&before, 2, &s.entries[1].text));
        let mut search = ConversationSearch::default();
        search.set_query("check".into(), &p.state.entries);
        p.search = Some(search);
        let visible = s.entries[1].text.clone();
        s.entries[1].text.push_str("not yet displayed");
        p.apply_snapshot(Arc::new(s));
        assert!(!p.add_to_draft(&p.owner.clone(), 2, "replaced"));
        assert!(p.add_to_draft(&p.owner.clone(), 2, &visible));
        assert_eq!(p.search.as_ref().unwrap().current(), Some(2));
        p.draft
            .active
            .input
            .perform(text_editor::Action::Edit(text_editor::Edit::Insert('追')));
        assert_eq!(
            p.draft.active.input.text(),
            "草稿 \n\n  原文\n  第二行 \n\n> check\n> \n> 代码\n> \n\n追"
        );
        assert!(p.draft.active.images.is_empty() && p.pending.is_none());
    }

    #[test]
    fn consecutive_draft_additions_share_a_blank_line_and_count_only_missing_bytes() {
        let mut p = Panel::new("/project".into());
        p.draft.active.input = text_editor::Content::with_text("keep \n\n\n");
        assert!(p.append_to_draft("reply", true));
        assert!(p.append_to_draft("```rust\nanswer()\n```\n\n", false));
        assert!(p.append_to_draft("src/demo.rs", false));
        assert_eq!(
            p.draft.active.input.text(),
            "keep \n\n\n> reply\n\n```rust\nanswer()\n```\n\nsrc/demo.rs"
        );

        let prefix = sized_draft(MAX_PROMPT_BYTES - "\n\n问".len());
        p.draft.active.input = text_editor::Content::with_text(&format!("{prefix}\n"));
        assert!(p.append_to_draft("问", false));
        assert_eq!(p.draft.active.input.text().len(), MAX_PROMPT_BYTES);
        let over = format!("{prefix}x\n\n");
        p.draft.active.input = text_editor::Content::with_text(&over);
        assert!(!p.append_to_draft("问", false));
        assert_eq!(p.draft.active.input.text(), over);
    }

    #[test]
    fn streaming_keeps_only_unchanged_reply_rendering_in_this_thread() {
        fn render(p: &Panel, index: usize, light: bool) -> Paragraph {
            let slot = &p.replies[index];
            let _view = markdown_view(
                &p.state.entries[index],
                slot,
                Some(&p.owner),
                Color::WHITE,
                Color::WHITE,
                light,
            );
            slot.borrow().as_ref().unwrap().blocks[1].1.clone().unwrap()
        }

        let mut p = Panel::new("/project".into());
        let mut state = snapshot("/project", Some("one"));
        state.running = true;
        for i in 0..72 {
            state.entries.push(entry(2 * i + 1, "user", "question"));
            let mut answer = entry(
                2 * i + 2,
                "assistant",
                "[source](foo.rs)\n\n~~~rust\nlet value = 42;\n~~~",
            );
            answer.paths.push("foo.rs".into());
            state.entries.push(answer);
        }
        p.apply_snapshot(Arc::new(state.clone()));
        let history: Vec<_> = (1..144).step_by(2).map(|i| render(&p, i, false)).collect();
        p.draft.active.input = text_editor::Content::with_text("next");
        assert!(Rc::ptr_eq(&history[0].0, &render(&p, 1, false).0));
        state.entries[143].text.push_str("\n\nmore");
        state.entries[141].paths.clear();
        p.apply_snapshot(Arc::new(state.clone()));
        assert!(p.replies[141].borrow().is_none());
        assert!(p.replies[143].borrow().is_none());
        for (i, old) in history.iter().take(70).enumerate() {
            assert!(Rc::ptr_eq(&old.0, &render(&p, 2 * i + 1, false).0));
        }
        assert!(!Rc::ptr_eq(&history[0].0, &render(&p, 1, true).0));
        state.entries.remove(0);
        p.apply_snapshot(Arc::new(state.clone()));
        assert_eq!(p.replies.len(), 143);
        assert!(p.replies.iter().all(|slot| slot.borrow().is_none()));
        let _ = render(&p, 0, false);
        state.thread_id = Some("two".into());
        p.apply_snapshot(Arc::new(state));
        assert!(p.replies[0].borrow().is_none());
    }

    #[test]
    fn a_restored_paragraph_reflows_at_the_current_width() {
        let renderer = iced::Renderer::Secondary(crate::test_renderer::software_renderer());
        let mut slot = None;
        let mut count = 0;
        let mut measure = |width| {
            let mut view = paragraph(&mut slot, &mut count, 15., false, || {
                vec![span(
                    "This native paragraph must reflow when resized. ".repeat(5),
                )]
            });
            // A filtered search drops the enclosing transcript widget tree.
            let mut tree = Tree::new(view.as_widget());
            view.as_widget_mut()
                .layout(
                    &mut tree,
                    &renderer,
                    &layout::Limits::new(Size::ZERO, Size::new(width, 1200.)),
                )
                .size()
                .height
        };
        let wide = measure(720.);
        assert!(measure(250.) > wide);
        assert_eq!(measure(720.), wide);
        assert_eq!(count, 1);
    }

    #[test]
    fn dense_code_still_renders_without_retaining_unbounded_spans() {
        let mut retained = 0;
        let mut slot = None;
        let _full = paragraph(&mut slot, &mut retained, 13., true, || {
            vec![span("a"); 2049]
        });
        assert!(slot.is_none());
        assert_eq!(retained, 0);
    }

    #[test]
    fn native_code_button_quotes_only_the_rendered_block_and_keeps_source_links() {
        let mut p = Panel::new("/project".into());
        let mut state = snapshot("/project", Some("one"));
        state.running = true;
        let shown = "~~~rust\nlet code = \"```\";\n// [docs](docs.md)\n~~~\n\nOther\n\n```python\nprint(7)\n```";
        state.entries.push(entry(5, "assistant", shown));
        state.entries[0].paths.push("docs.md".into());
        p.apply_snapshot(Arc::new(state.clone()));
        p.draft.active.input = text_editor::Content::with_text("existing");
        let mut messages = vec![];
        {
            let renderer = iced::Renderer::Secondary(crate::test_renderer::software_renderer());
            let mut view = markdown_view(
                &p.state.entries[0],
                &p.replies[0],
                Some(&p.owner),
                Color::WHITE,
                Color::WHITE,
                false,
            );
            let mut tree = Tree::new(view.as_widget());
            let bounds = Rectangle::with_size(Size::new(310., 320.));
            let node = view.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, bounds.size()),
            );
            let layout = Layout::new(&node);
            for event in [
                mouse::Event::ButtonPressed(mouse::Button::Left),
                mouse::Event::ButtonReleased(mouse::Button::Left),
            ] {
                view.as_widget_mut().update(
                    &mut tree,
                    &Event::Mouse(event),
                    layout,
                    mouse::Cursor::Available(iced::Point::new(190., 22.)),
                    &renderer,
                    &mut iced::advanced::clipboard::Null,
                    &mut Shell::new(&mut messages),
                    &bounds,
                );
            }
        }
        let [Message::Codex(Action::QuoteCode(owner, id, index, rendered))] = &messages[..] else {
            panic!("quote button must produce a single draft action");
        };
        state.entries[0].text.push_str("\nmore tokens");
        p.apply_snapshot(Arc::new(state));
        assert!(p.quote_code(owner, *id, *index, rendered));
        assert!(!p.quote_code(owner, *id, *index, rendered));
        p.draft
            .active
            .input
            .perform(text_editor::Action::Edit(text_editor::Edit::Insert('X')));
        assert_eq!(
            p.draft.active.input.text(),
            "existing\n\n````rust\nlet code = \"```\";\n// [docs](docs.md)\n````\n\nX"
        );
        assert!(p.pending.is_none());
    }

    #[test]
    fn code_quotes_check_owner_entry_language_streaming_prefix_and_utf8_limit() {
        let mut p = Panel::new("/project".into());
        let mut state = snapshot("/project", Some("one"));
        let partial = "~~~x`unsafe\npartial";
        let big = format!("~~~rs\n{}\n~~~", "问".repeat(MAX_PROMPT_BYTES / 3));
        state.entries = vec![
            entry(1, "user", partial),
            entry(2, "assistant", "~~~x`unsafe\npartial answer\n~~~"),
            entry(3, "assistant", &big),
            entry(4, "assistant", "~~~js\n  \n~~~"),
        ];
        p.apply_snapshot(Arc::new(state.clone()));
        let owner = p.owner.clone();
        assert!(!p.quote_code(&owner, 1, 0, partial));
        assert!(!p.quote_code(&owner, 2, 1, partial));
        assert!(!p.quote_code(&owner, 4, 0, &state.entries[3].text));
        assert!(!p.quote_code(&owner, 2, 0, "~~~x`unsafe\nCHANGED"));
        assert!(!p.quote_code(&owner, 3, 0, &big));
        assert!(p.error.as_deref().unwrap().contains("128 KiB"));
        assert!(p.draft.is_empty());
        assert!(p.quote_code(&owner, 2, 0, partial));
        assert_eq!(p.draft.active.input.text(), "```\npartial\n```\n\n");
        assert_eq!(code_language("c++"), "c++");
        assert_eq!(code_language("-bad"), "");
        assert_eq!(code_language("sh|command"), "");
        assert_eq!(code_language("js\u{202e}"), "");
        state.thread_id = Some("two".into());
        p.apply_snapshot(Arc::new(state));
        assert!(!p.quote_code(&owner, 2, 0, partial));
        assert!(p.draft.is_empty());
    }

    #[test]
    fn compact_progress_keeps_scroll_anchor_and_approval_evidence() {
        let mut p = Panel::new("/project".into());
        let mut state = snapshot("/project", Some("one"));
        state
            .entries
            .push(entry(1, "assistant", "~~~js\nalert()\n~~~"));
        state.active_plan = Some(format!("{}\n✓ Test\n▸ Build\n○ Check", "long ".repeat(200)));
        state.reasoning_summary = Some("reasoning\n".repeat(160));
        state.approval = Some(Approval {
            token: 812,
            kind: "command".into(),
            text: format!("{}End of original request", "+ change\n".repeat(600)),
            command: "bounded command".into(),
            summary: "review command".into(),
            cwd: "/project".into(),
            diff: String::new(),
            paths: vec![],
        });
        p.apply_snapshot(Arc::new(state.clone()));
        let turn = p.turn.clone();
        p.navigation.read(Some(Anchor { id: 1, inset: 12. }));
        let caption = progress_caption(&state).unwrap();
        assert_eq!(caption, "计划 1/3 · 思考中 · Build");
        let renderer = iced::Renderer::Secondary(crate::test_renderer::software_renderer());
        let height = |p: &Panel| {
            let mut view = p.progress_view(caption.clone(), true);
            let mut tree = Tree::new(view.as_widget());
            view.as_widget_mut()
                .layout(
                    &mut tree,
                    &renderer,
                    &layout::Limits::new(Size::ZERO, Size::new(340., 400.)),
                )
                .size()
                .height
        };
        assert!(height(&p) < 32.);
        let _ = p.toggle_progress(&turn);
        assert!(p.progress_open);
        assert!((80.0..115.0).contains(&height(&p)));
        assert_eq!(p.navigation.anchor.unwrap().inset, 12.);
        let approval = p.state.approval.as_ref().unwrap();
        assert_eq!(approval.token, 812);
        assert!(format_approval(approval).ends_with("End of original request"));
        assert!(!p.quote_code(&p.owner.clone(), 1, 0, &state.entries[0].text));
        state.thread_id = Some("two".into());
        p.apply_snapshot(Arc::new(state));
        let _ = p.toggle_progress(&turn);
        assert!(!p.progress_open);
    }

    #[test]
    fn draft_actions_reject_stale_empty_tools_and_oversize_utf8_quotes() {
        let mut p = Panel::new("/project".into());
        let mut s = snapshot("/project", Some("one"));
        s.entries = vec![
            entry(0, "user", "pending"),
            entry(1, "activity", "tool"),
            entry(2, "user", " \n"),
            entry(3, "assistant", &"汉".repeat(MAX_PROMPT_BYTES / 3)),
            entry(4, "user", "ok"),
        ];
        p.apply_snapshot(Arc::new(s.clone()));
        let owner = p.owner.clone();
        for entry in &s.entries[..3] {
            assert!(!p.add_to_draft(&owner, entry.id, &entry.text));
        }
        assert!(!p.add_to_draft(&owner, 99, "stale"));
        assert!(p.error.is_none());
        assert!(!p.add_to_draft(&owner, 3, &s.entries[3].text));
        assert!(p.error.as_deref().unwrap().contains("128 KiB"));
        assert!(p.draft.is_empty());
        p.draft.active.input = text_editor::Content::with_text("keep this draft");
        assert!(!p.add_to_draft(&owner, 3, &s.entries[3].text));
        assert_eq!(p.draft.active.input.text(), "keep this draft");
        assert_eq!(owner, p.owner);
        p.switching = true;
        assert!(!p.add_to_draft(&owner, 4, "ok"));
        s.thread_id = Some("two".into());
        p.apply_snapshot(Arc::new(s));
        assert!(!p.add_to_draft(&owner, 4, "ok"));
        assert!(p.draft.is_empty());
        assert!(p.add_to_draft(&p.owner.clone(), 4, "ok"));
        assert_eq!(p.draft.active.input.text(), "ok");
        p.mark_queued();
        assert!(p.add_to_draft(&p.owner.clone(), 4, "ok"));
        assert_eq!(p.draft.active.input.text(), "ok");
        assert!(p.pending.is_some());
    }

    #[test]
    fn question_order_ignores_pending_echo_and_find_does_not_consume_updates() {
        let mut p = Panel::new("/project".into());
        let mut s = snapshot("/project", Some("one"));
        s.entries = vec![
            entry(1, "user", "a"),
            entry(2, "assistant", "b"),
            entry(3, "user", "c"),
            entry(4, "assistant", "d"),
        ];
        p.apply_snapshot(Arc::new(s.clone()));
        p.draft.active.input = text_editor::Content::with_text("follow up");
        let owner = p.owner.clone();
        let scope = p.navigation.scope.clone();
        let first = Some(Anchor { id: 1, inset: 0.0 });
        assert_eq!(p.navigation.question(&s.entries, true), Some(3));
        assert_eq!(p.navigation.question(&s.entries, false), None);
        p.read(
            &scope,
            Some(Anchor {
                id: 1,
                inset: -36.0,
            }),
        );
        assert_eq!(p.navigation.question(&s.entries, false), Some(1));
        p.read(
            &scope,
            Some(Anchor {
                id: 1,
                inset: 120.0,
            }),
        );
        assert_eq!(p.navigation.question(&s.entries, true), Some(1));
        p.read(&scope, first);
        assert_eq!(p.navigation.question(&s.entries, true), None);
        assert_eq!(p.navigation.question(&s.entries, false), Some(3));

        s.entries.insert(0, entry(8, "user", "earlier"));
        s.entries.last_mut().unwrap().status = "done".into();
        p.apply_snapshot(Arc::new(s.clone()));
        assert_eq!(p.navigation.question(&s.entries, true), Some(8));
        assert!(!p.navigation.unread);
        let mut search = ConversationSearch::default();
        search.set_query("b".into(), &s.entries);
        p.search = Some(search);
        p.read(&scope, None);
        s.entries[4].text.push('!');
        p.apply_snapshot(Arc::new(s.clone()));
        assert!(p.navigation.unread);
        assert_eq!(p.search.take().unwrap().current(), Some(2));
        assert_eq!(p.navigation.anchor, first);
        assert_eq!(p.owner, owner);
        assert_eq!(p.draft.active.input.text(), "follow up");
        p.read(&scope, None);
        s.entries.push(entry(0, "user", "pending"));
        p.apply_snapshot(Arc::new(s.clone()));
        assert_eq!(p.navigation.question(&s.entries, true), Some(3));
        assert!(!p.navigation.unread);
    }

    #[test]
    fn rolling_history_limit_and_thread_switch_never_retarget_a_queued_scroll() {
        let mut p = Panel::new("/project".into());
        let mut s = snapshot("/project", Some("one"));
        s.entries = (1..=256).map(|id| entry(id, "user", "prompt")).collect();
        p.apply_snapshot(Arc::new(s.clone()));
        let old = p.navigation.scope.clone();
        let top = Some(Anchor { id: 1, inset: 30.0 });
        p.read(&old, top);
        s.entries.remove(0);
        s.entries.push(entry(257, "assistant", "result"));
        p.apply_snapshot(Arc::new(s.clone()));
        p.read(&old, top);
        assert_eq!(p.navigation.anchor, Some(Anchor { id: 2, inset: 0.0 }));
        assert!(p.navigation.unread);
        s.thread_id = Some("other".into());
        s.entries = vec![entry(1, "user", "another conversation")];
        p.apply_snapshot(Arc::new(s));
        p.read(&old, top);
        assert_eq!(p.navigation.anchor, None);
        assert!(!p.navigation.unread);
    }

    #[test]
    fn provisional_prompt_keeps_its_position_only_on_durable_confirmation() {
        let mut p = Panel::new("/project".into());
        let mut s = snapshot("/project", Some("one"));
        s.entries.push(entry(5, "user", "old"));
        p.apply_snapshot(Arc::new(s.clone()));
        p.draft.active.input = text_editor::Content::with_text("a long prompt");
        p.mark_queued();
        s.running = true;
        s.entries.insert(0, entry(6, "user", "older"));
        s.entries.push(entry(0, "user", "a long prompt"));
        p.apply_snapshot(Arc::new(s.clone()));
        assert!(p.pending.is_some());
        let scope = p.navigation.scope.clone();
        p.read(&scope, Some(Anchor { id: 0, inset: 80.0 }));
        s.entries.last_mut().unwrap().id = 7;
        p.apply_snapshot(Arc::new(s.clone()));
        assert!(p.pending.is_none());
        assert_eq!(p.navigation.anchor, Some(Anchor { id: 7, inset: 80.0 }));
        s.running = false;
        p.apply_snapshot(Arc::new(s.clone()));
        assert!(p.draft.is_empty());

        p.draft.active.input = text_editor::Content::with_text("unconfirmed");
        p.mark_queued();
        s.revision += 1;
        p.apply_snapshot(Arc::new(s));
        assert!(p.draft.composer_empty());
        assert!(p.draft.recover());
        assert_eq!(p.draft.active.input.text(), "unconfirmed");
    }

    #[test]
    fn same_frame_copy_and_cut_follow_draft_edits_without_crossing_turns() {
        use keyboard::{key, Key, Modifiers};
        use text_editor::{Binding, KeyPress, Status};
        let mut p = Panel::new("/project".into());
        p.draft.active.input = text_editor::Content::with_text("下一条\nkeep this");
        p.draft.active.unconfirmed = true;
        let shortcut = |letter: &str, physical| KeyPress {
            key: Key::Character(letter.into()),
            modified_key: Key::Character(letter.into()),
            physical_key: key::Physical::Code(physical),
            modifiers: Modifiers::COMMAND,
            text: None,
            status: Status::Focused { is_hovered: false },
        };
        let copy = shortcut("c", key::Code::KeyC);
        assert!(matches!(
            p.composer_binding(copy.clone(), false),
            Some(Binding::Copy)
        ));
        assert!(matches!(
            p.composer_binding(shortcut("v", key::Code::KeyV), true),
            Some(Binding::Sequence(parts)) if matches!(parts.as_slice(), [Binding::Custom(_), Binding::Paste, Binding::Custom(_)])
        ));
        let Some(Binding::Custom(Message::Codex(Action::DraftSelection { owner, turn, cut }))) =
            p.composer_binding(copy, true)
        else {
            panic!("expected deferred copy")
        };
        assert!(!cut);
        assert!(p.draft_selection(&owner, &turn, cut).is_none());
        p.edit_draft(text_editor::Action::SelectAll);
        assert_eq!(
            p.draft_selection(&owner, &turn, cut).as_deref(),
            Some("下一条\nkeep this")
        );
        let Some(Binding::Custom(Message::Codex(Action::DraftSelection { cut, .. }))) =
            p.composer_binding(shortcut("x", key::Code::KeyX), true)
        else {
            panic!("expected deferred cut")
        };
        assert!(cut);
        assert!(p.draft_selection(&Id::unique(), &turn, cut).is_none());
        assert!(p.draft_selection(&owner, &Id::unique(), cut).is_none());
        assert_eq!(
            p.draft_selection(&owner, &turn, cut).as_deref(),
            Some("下一条\nkeep this")
        );
        assert!(p.draft.composer_empty() && !p.draft.active.unconfirmed);
    }

    #[test]
    fn shortcut_submission_requires_the_focused_composer_and_find_keys_never_submit() {
        use keyboard::{key, Key, Modifiers};
        use text_editor::{Binding, KeyPress, Status};
        let mut p = Panel::new("/project".into());
        let mut press = KeyPress {
            key: Key::Named(key::Named::Enter),
            modified_key: Key::Named(key::Named::Enter),
            physical_key: key::Physical::Code(key::Code::Enter),
            modifiers: Modifiers::CTRL,
            text: None,
            status: Status::Active,
        };
        assert!(p.composer_binding(press.clone(), false).is_none());
        press.status = Status::Focused { is_hovered: false };
        assert!(matches!(
            p.composer_binding(press.clone(), false),
            Some(Binding::Custom(Message::Codex(Action::SubmitShortcut(
                None
            ))))
        ));
        press.key = Key::Character("f".into());
        press.text = Some("f".into());
        assert!(matches!(
            p.composer_binding(press, false),
            Some(Binding::Custom(Message::Codex(Action::Find)))
        ));
        let f3 = Key::Named(key::Named::F3);
        assert!(p.search_key(&f3, Modifiers::NONE).is_none());
        p.search = Some(ConversationSearch::default());
        assert!(matches!(
            p.search_key(&f3, Modifiers::SHIFT),
            Some(Action::FindStep(true))
        ));
        assert!(matches!(
            p.search_key(&f3, Modifiers::NONE),
            Some(Action::FindStep(false))
        ));
        assert!(p.search_key(&f3, Modifiers::CTRL).is_none());
        p.history = true;
        assert!(p.search_key(&f3, Modifiers::NONE).is_none());
    }

    #[test]
    fn conversation_search_counts_messages_and_tracks_ids_through_streaming_and_paging() {
        let mut entries = vec![
            entry(2, "user", "蓝图 [É]，[é]"),
            entry(3, "assistant", "E doesn't match a literal bracket"),
            entry(4, "activity", "2 项操作"),
        ];
        entries[2].details = "工具输出 [É]".into();
        entries[2].paths.push("docs/[é].png".into());
        let mut search = ConversationSearch::default();
        search.set_query(" [é] ".into(), &entries);
        assert_eq!(search.hits, [2, 4]);
        search.step(true);
        assert_eq!(search.current(), Some(4));
        assert!(search.excerpt(&entries[2]).is_some());

        entries.insert(0, entry(1, "assistant", "较早的 [É]"));
        entries[2].text.push_str(" [é]");
        entries.push(entry(5, "activity", "image"));
        entries[4].paths.push("images/[É].jpg".into());
        search.refresh(&entries);
        assert_eq!(search.hits, [1, 2, 3, 4, 5]);
        assert_eq!(search.current(), Some(4));
        search.step(false);
        search.step(false);
        assert_eq!(search.current(), Some(1));
        entries.remove(0);
        search.refresh(&entries);
        assert_eq!(search.current(), Some(2));
        search.set_query("not found".into(), &entries);
        search.step(true);
        assert_eq!(search.current(), None);
        search.set_query("  ".into(), &entries);
        assert!(search.pattern.is_none() && search.hits.is_empty());
    }

    #[test]
    fn turn_search_follows_confirmed_questions_and_retires_old_reveal_tokens() {
        let mut entries = vec![
            entry(90, "assistant", "src/a.rs"),
            entry(18, "user", "first"),
            entry(19, "assistant", "src/a.rs"),
            entry(2, "user", "second"),
            entry(3, "assistant", "src/a.rs"),
            entry(0, "user", "src/a.rs"),
        ];
        let mut search = ConversationSearch::default();
        search.set_query("#2 SRC/A.RS".into(), &entries);
        assert_eq!(search.hits, [3]);
        let stale = search.reveal.clone();
        entries.insert(0, entry(99, "user", "older"));
        search.refresh(&entries);
        assert_eq!(search.hits, [19]);
        assert_ne!(search.reveal, stale);
        search.set_query("#last".into(), &entries);
        assert_eq!(search.hits, [2, 3]);
        search.set_scope(FindScope::Replies, &entries);
        assert_eq!(search.hits, [3]);
        entries.push(entry(7, "user", "latest"));
        entries.push(entry(8, "assistant", ""));
        search.refresh(&entries);
        assert!(search.hits.is_empty());
        entries[8].text = "streaming".into();
        search.refresh(&entries);
        assert_eq!(search.hits, [8]);
    }

    #[test]
    fn find_scope_keeps_included_hits_and_falls_back_to_first_when_excluded() {
        let mut entries = vec![
            entry(21, "user", "test"),
            entry(3, "assistant", "TEST"),
            entry(4, "activity", "operation"),
            entry(5, "user", "test again"),
            entry(6, "assistant", "test plan"),
            entry(0, "user", "test in flight"),
        ];
        entries[2].details = "test output".into();
        entries[2].item_type = "fileChange".into();
        entries[2].paths.push("test.rs".into());
        entries[4].item_type = "plan".into();
        let mut search = ConversationSearch::default();
        search.set_query(" test ".into(), &entries);
        assert_eq!(search.scope, FindScope::All);
        assert_eq!(search.hits, [21, 3, 4, 5, 6, 0]);
        search.step(true);
        assert_eq!(search.current(), Some(0));
        assert!(search.reveal.is_none());
        search.step(true);
        search.set_scope(FindScope::Replies, &entries);
        assert_eq!(search.hits, [3, 6]);
        assert_eq!(search.current(), Some(6));
        search.set_scope(FindScope::Questions, &entries);
        assert_eq!(search.hits, [21, 5]);
        assert_eq!(search.current(), Some(21));
        search.set_scope(FindScope::Activities, &entries);
        assert_eq!(search.hits, [4]);
        entries.insert(0, entry(42, "activity", "test in older turn"));
        search.refresh(&entries);
        assert_eq!(search.hits, [42, 4]);
        assert_eq!(search.current(), Some(4));
        search.set_scope(FindScope::Changes, &entries);
        assert_eq!(search.hits, [4]);
        entries[3].item_type = "commandExecution".into();
        search.refresh(&entries);
        assert!(search.hits.is_empty());
        search.set_scope(FindScope::Activities, &entries);
        search.set_query(String::new(), &entries);
        assert!(search.reveal.is_none());
        assert_eq!(search.scope, FindScope::Activities);
    }

    #[test]
    fn reveal_tracks_only_the_selected_durable_match_and_does_not_change_the_draft() {
        let mut p = Panel::new("/project".into());
        let mut s = snapshot("/project", Some("one"));
        s.running = true;
        s.entries = vec![
            entry(1, "user", "match"),
            entry(2, "activity", "unrelated"),
            entry(3, "activity", "match"),
            entry(4, "assistant", "match"),
        ];
        p.apply_snapshot(Arc::new(s.clone()));
        p.draft.active.input = text_editor::Content::with_text("keep");
        let owner = p.owner.clone();
        p.expanded.insert(2);
        let search = p.search.get_or_insert_with(ConversationSearch::default);
        search.set_query("match".into(), &s.entries);
        let old = search.reveal.clone().unwrap();
        search.set_scope(FindScope::Activities, &s.entries);
        search.collapsed = true;
        let target = search.reveal.clone().unwrap();
        p.reveal_hit(&old);
        assert!(p.search.is_some() && p.navigation.anchor.is_none());
        assert_eq!(p.expanded, HashSet::from([2]));
        p.reveal_hit(&target);
        assert!(p.search.is_none() && p.navigation.selected(3));
        assert_eq!(p.expanded, HashSet::from([2, 3]));
        s.entries[3].text.push('!');
        p.apply_snapshot(Arc::new(s.clone()));
        assert!(p.navigation.selected(3) && p.navigation.unread);

        let search = p.search.get_or_insert_with(ConversationSearch::default);
        assert_eq!(search.scope, FindScope::All);
        search.set_query("match".into(), &s.entries);
        let prompt = search.reveal.clone().unwrap();
        s.entries.remove(0);
        p.apply_snapshot(Arc::new(s.clone()));
        p.reveal_hit(&prompt);
        assert_eq!(p.search.as_ref().unwrap().current(), Some(3));
        let before_switch = p.search.as_ref().unwrap().reveal.clone().unwrap();
        s.thread_id = Some("two".into());
        p.apply_snapshot(Arc::new(s.clone()));
        assert!(p.search.is_none());
        s.thread_id = Some("one".into());
        s.entries.insert(0, entry(1, "user", "match"));
        p.apply_snapshot(Arc::new(s.clone()));
        let search = p.search.get_or_insert_with(ConversationSearch::default);
        search.set_query("match".into(), &s.entries);
        let current = search.reveal.clone().unwrap();
        p.reveal_hit(&before_switch);
        assert!(p.search.is_some() && p.navigation.anchor.is_none());
        p.reveal_hit(&current);
        assert!(p.search.is_none() && p.navigation.selected(1));
        assert_eq!(p.navigation.question(&s.entries, true), None);
        assert_ne!(p.owner, owner);
        assert_eq!(p.draft.active.input.text(), "keep");
        assert!(p.pending.is_none());
    }

    #[test]
    fn native_find_field_owns_alt_enter_and_never_submits_or_advances_the_hit() {
        let entries = [entry(11, "assistant", "match")];
        let owner = Id::unique();
        let mut search = ConversationSearch::default();
        search.set_query("match".into(), &entries);
        let mut view = search.toolbar(&owner, &entries, 380.0, true);
        let mut tree = Tree::new(view.as_widget());
        let renderer = iced::Renderer::Secondary(crate::test_renderer::software_renderer());
        let bounds = Rectangle::with_size(Size::new(344.0, 120.0));
        let node = view.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, bounds.size()),
        );
        assert!(node.size().height < 80.0);
        let layout = Layout::new(&node);
        view.as_widget_mut().operate(
            &mut tree,
            layout,
            &renderer,
            &mut iced::advanced::widget::operation::focusable::focus(SEARCH_INPUT),
        );
        let mut messages = Vec::new();
        let key = keyboard::Key::Named(keyboard::key::Named::Enter);
        for repeat in [false, true] {
            let mut shell = Shell::new(&mut messages);
            view.as_widget_mut().update(
                &mut tree,
                &Event::Keyboard(keyboard::Event::KeyPressed {
                    key: key.clone(),
                    modified_key: key.clone(),
                    physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Enter),
                    modifiers: keyboard::Modifiers::ALT,
                    location: keyboard::Location::Standard,
                    text: None,
                    repeat,
                }),
                layout,
                mouse::Cursor::Unavailable,
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &bounds,
            );
            assert!(shell.is_event_captured());
        }
        assert!(
            matches!(&messages[..], [Message::Codex(Action::FindReveal(Some(token)))] if Some(token) == search.reveal.as_ref())
        );
    }

    #[test]
    fn clearing_search_leaves_approval_and_expansion_state_intact() {
        let mut p = Panel::new("/project".into());
        let mut next = snapshot("/project", Some("one"));
        next.running = true;
        next.entries.push(entry(4, "activity", "pending"));
        next.approval = Some(Approval {
            token: 27,
            kind: "command".into(),
            text: "approve?".into(),
            summary: String::new(),
            cwd: String::new(),
            command: String::new(),
            diff: String::new(),
            paths: vec![],
        });
        p.apply_snapshot(Arc::new(next.clone()));
        p.expanded.insert(4);
        p.search = Some(ConversationSearch::default());
        p.search
            .as_mut()
            .unwrap()
            .set_query("missing".into(), &p.state.entries);
        next.entries[0].details = "missing".into();
        p.apply_snapshot(Arc::new(next));
        assert_eq!(p.search.as_ref().unwrap().current(), Some(4));
        assert!(matches!(p.escape_action(), Action::FindClose));
        p.search = None;
        assert!(p.expanded.contains(&4));
        assert_eq!(p.state.approval.as_ref().unwrap().token, 27);
        assert!(matches!(p.escape_action(), Action::Stop(_)));
        let search = p.search.get_or_insert_with(ConversationSearch::default);
        search.set_scope(FindScope::Activities, &p.state.entries);
        search.set_query("missing".into(), &p.state.entries);
        let token = search.reveal.clone().unwrap();
        p.reveal_hit(&token);
        assert!(p.navigation.selected(4));
        assert_eq!(p.state.approval.as_ref().unwrap().token, 27);
    }

    #[test]
    fn drafts_follow_confirmed_project_and_thread_including_the_unsent_first_message() {
        let mut p = Panel::new("/project".into());
        p.apply_snapshot(Arc::new(snapshot("/project", None)));
        p.draft.active.input = text_editor::Content::with_text("new thread");
        p.apply_snapshot(Arc::new(snapshot("/project", Some("one"))));
        assert!(p.draft.is_empty());
        let owner = p.owner.clone();
        p.draft.active.input = text_editor::Content::with_text("project one\n草稿");
        p.search = Some(ConversationSearch::default());
        p.image_path = Some("pending.png".into());
        p.switching = true;
        let mut waiting = snapshot("/project", Some("one"));
        waiting.ready = false;
        p.apply_snapshot(Arc::new(waiting));
        assert!(p.switching);
        assert_eq!(p.owner, owner);
        p.apply_snapshot(Arc::new(snapshot("/project", Some("two"))));
        assert!(p.has_draft("one"));
        assert!(p.search.is_none() && p.image_path.is_none());
        assert!(!p.switching && p.draft.is_empty());
        assert_ne!(p.owner, owner);
        p.draft.active.input = text_editor::Content::with_text("second");
        p.apply_snapshot(Arc::default());
        p.apply_snapshot(Arc::new(snapshot("/different", Some("one"))));
        assert!(p.draft.is_empty());
        p.apply_snapshot(Arc::new(snapshot("/project", Some("one"))));
        assert_eq!(p.draft.active.input.text(), "project one\n草稿");
        assert_ne!(p.owner, owner);
        p.apply_snapshot(Arc::new(snapshot("/project", None)));
        assert_eq!(p.draft.active.input.text(), "new thread");
    }

    #[test]
    fn closing_during_paste_retires_the_read_and_permission_confirmation() {
        let mut p = Panel::new("/project".into());
        p.draft.active.input = text_editor::Content::with_text("preserve");
        let old = p.owner.clone();
        p.reading_image = Some(old.clone());
        p.confirm_full = Some(1);
        assert!(!p.request_close());
        assert!(p.reading_image.is_none() && p.confirm_full.is_none());
        assert_ne!(old, p.owner);
        assert_eq!(p.draft.active.input.text(), "preserve");
    }

    #[test]
    fn closing_protects_parked_pending_and_recoverable_drafts_until_explicit_discard() {
        let mut p = Panel::new("/project".into());
        p.apply_snapshot(Arc::new(snapshot("/project", Some("one"))));
        assert!(p.request_close());
        p.draft.active.input = text_editor::Content::with_text("keep me");
        p.apply_snapshot(Arc::new(snapshot("/project", Some("two"))));
        assert!(!p.request_close());
        let first = p.close_confirmation.clone().unwrap();
        assert!(!p.request_close());
        assert!(matches!(p.escape_action(), Action::CancelClose));
        p.close_confirmation = None;
        p.apply_snapshot(Arc::new(snapshot("/project", Some("one"))));
        assert_eq!(p.draft.active.input.text(), "keep me");
        p.mark_queued();
        assert!(!p.request_close());
        assert_ne!(p.close_confirmation, Some(first));
        p.close_confirmation = None;
        p.draft.save_unconfirmed(p.pending.take().unwrap());
        assert!(p.draft.composer_empty());
        p.apply_snapshot(Arc::new(snapshot("/project", Some("two"))));
        assert!(p.has_draft("one"));
        assert!(!p.has_draft("two"));
        assert!(!p.request_close());
        assert!(matches!(p.escape_action(), Action::CancelClose));
    }

    #[test]
    fn interrupted_thread_start_restores_draft_on_plain_idle() {
        let mut p = Panel::new("/project".into());
        let idle = snapshot("/project", None);
        p.apply_snapshot(Arc::new(idle.clone()));
        p.draft.active.input = text_editor::Content::with_text("before start");
        p.mark_queued();
        let mut stopping = idle.clone();
        stopping.running = true;
        stopping.entries.push(entry(0, "user", "before start"));
        p.apply_snapshot(Arc::new(stopping));
        p.apply_snapshot(Arc::new(idle));
        assert_eq!(p.draft.active.input.text(), "before start");
        assert!(p.pending.is_none());
    }

    #[test]
    fn repeated_failures_rotate_all_followups_without_reusing_a_turn_token() {
        let mut p = Panel::new("/project".into());
        let mut s = snapshot("/project", Some("one"));
        p.apply_snapshot(Arc::new(s.clone()));
        p.draft.active.input = text_editor::Content::with_text("first");
        for followup in ["second", "unsent"] {
            let turn = p.turn.clone();
            p.mark_queued();
            assert_ne!(p.turn, turn);
            s.error = None;
            s.running = true;
            p.apply_snapshot(Arc::new(s.clone()));
            assert!(!p.can_switch_draft());
            p.draft.active.input = text_editor::Content::with_text(followup);
            s.running = false;
            s.error = Some("failed".into());
            p.apply_snapshot(Arc::new(s.clone()));
            assert_eq!(p.draft.active.input.text(), followup);
            assert!(!p.draft.active.unconfirmed);
        }
        p.apply_snapshot(Arc::new(snapshot("/project", Some("two"))));
        assert!(p.draft.is_empty());
        p.apply_snapshot(Arc::new(s));
        assert!(p.can_switch_draft());
        for (text, unconfirmed) in [("second", true), ("first", true), ("unsent", false)] {
            assert!(p.draft.switch());
            assert_eq!(p.draft.active.input.text(), text);
            assert_eq!(p.draft.active.unconfirmed, unconfirmed);
            assert_eq!(p.draft.saved.len(), 2);
            assert!(p.pending.is_none());
        }
    }

    #[test]
    fn failed_turn_restores_only_unconfirmed_messages_and_never_overwrites_follow_up() {
        let mut p = Panel::new("/project".into());
        p.apply_snapshot(Arc::new(snapshot("/project", None)));
        p.draft.active.input = text_editor::Content::with_text("send me");
        p.mark_queued();
        p.draft.active.input = text_editor::Content::with_text("next draft");
        let mut running = snapshot("/project", Some("one"));
        running.running = true;
        running.entries.push(entry(0, "user", "send me"));
        p.apply_snapshot(Arc::new(running));
        assert!(p.pending.is_some());
        assert_eq!(p.draft.active.input.text(), "next draft");
        let mut failure = snapshot("/project", Some("one"));
        failure.error = Some("turn/start failed".into());
        p.apply_snapshot(Arc::new(failure.clone()));
        assert_eq!(p.draft.active.input.text(), "next draft");
        assert!(!p.draft.recover());
        p.draft.active.input = text_editor::Content::new();
        assert!(p.draft.recover());
        assert_eq!(p.draft.active.input.text(), "send me");

        p.mark_queued();
        failure.entries.push(entry(8, "user", "send me"));
        p.apply_snapshot(Arc::new(failure.clone()));
        assert!(
            p.draft.is_empty(),
            "a failed tool must not duplicate an accepted message"
        );
        p.draft.active.input = text_editor::Content::with_text("send me");
        p.mark_queued();
        p.apply_snapshot(Arc::new(failure));
        assert_eq!(
            p.draft.active.input.text(),
            "send me",
            "an earlier identical prompt is not an acknowledgement"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn project_images_are_rechecked_scoped_and_recoverable_after_turn_error() {
        let root = std::env::temp_dir().join(format!("frost-codex-image-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("图.png");
        image::RgbImage::new(2, 2).save(&file).unwrap();
        let project = root.to_str().unwrap();
        let mut p = Panel::new(project.into());
        let mut state = snapshot(project, Some("one"));
        state.entries.push(entry(2, "user", "look"));
        state.entries[0].paths.push("other.png".into());
        p.apply_snapshot(Arc::new(state.clone()));
        let old = p.owner.clone();
        for path in ["图.png", "./图.png"] {
            p.image_path = Some(path.to_owned());
            p.attach().unwrap();
        }
        assert_ne!(old, p.owner);
        assert_eq!(p.draft.active.images.len(), 1);
        let attached = p.draft.checked_attachments(&root).unwrap();
        assert!(p.add_to_draft(&p.owner.clone(), 2, "look"));
        assert_eq!(p.draft.checked_attachments(&root).unwrap(), attached);
        p.mark_queued();
        state.error = Some("turn/start failed".into());
        p.apply_snapshot(Arc::new(state.clone()));
        assert_eq!(p.draft.active.input.text(), "look");
        assert_eq!(
            p.draft.checked_attachments(&root).unwrap(),
            [Attachment::from(file.to_str().unwrap())]
        );
        p.apply_snapshot(Arc::new(snapshot(project, Some("two"))));
        assert!(p.draft.active.images.is_empty());
        p.apply_snapshot(Arc::new(state));
        std::fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink("/dev/null", &file).unwrap();
        assert!(p.draft.checked_attachments(&root).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
