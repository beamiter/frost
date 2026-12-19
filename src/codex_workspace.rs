//! Two distinct sources share one disclosure layout. A CLI projection only
//! observes the owning terminal. A project IDE opens a private App Server.
use crate::preview_syntax::{
    parse_markdown_blocks, parse_markdown_inlines, tokenize_line_stateful, Language, LineLexState,
    MdBlock, MdInline,
};
use crate::{Frost, Message, Session, TerminalState};
use iced::widget::{
    button, column, container, opaque, rich_text, row, scrollable, span, stack, text, text_editor,
    text_input, Space,
};
use iced::{Alignment, Color, Element, Length, Task};
use jterm_core::codex_conversation::{self as conversation, Conversation, Item};
use jterm_core::codex_ide::{Approval, Client, Snapshot};
use std::{
    collections::HashSet,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

const NATIVE_ROWS: usize = 7;

#[derive(Debug, Clone)]
pub(crate) enum Action {
    Open,
    Close,
    History,
    HistoryFilter(String),
    Tick,
    Root(String),
    Connect,
    Reconnect,
    Disconnect,
    Edit(text_editor::Action),
    Send,
    Stop,
    New,
    Refresh,
    Older,
    Archive(String),
    CycleModel,
    CycleEffort,
    Resume(String),
    Decide(u64, bool),
    Copy(String),
    Expand(u64),
    Preview(u64, String),
    Raw(usize, Option<u64>),
    Fold(usize, Option<u64>, u64),
    File(usize, Option<u64>, String),
}

#[derive(Default)]
pub(crate) struct Reader {
    direct: bool,
    scope: Option<Option<u64>>,
    raw: bool,
    model: Conversation,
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

    pub(crate) fn capture(&mut self, t: &TerminalState) {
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
        let now = Instant::now();
        if self
            .last
            .is_some_and(|last| now.duration_since(last) < Duration::from_millis(100))
        {
            self.dirty = true;
            return;
        }
        self.last = Some(now);
        self.dirty = false;
        let end = t.scrollback_len() + t.vt.screen.grid.rows();
        let mut split = end.saturating_sub(NATIVE_ROWS);
        // Short sessions can have a prompt near the top of a tall terminal.
        // Keep the actual cursor row in the native layer instead of rendering
        // a second stale, non-interactive copy as assistant prose.
        if t.is_cursor_visible() {
            split = split.min(t.scrollback_len() + t.get_cursor_pos().0);
        }
        if split <= floor {
            self.model = Conversation::default();
            return;
        }
        let (input, _) = t.rows_text(split, end, 16 * 1024);
        let (body, _) = t.rows_text(floor.max(split.saturating_sub(240)), split, 96 * 1024);
        let project =
            |s: &str| conversation::project(&s.lines().map(str::to_owned).collect::<Vec<_>>());
        let mut model = project(&body);
        if project(&input).blocked
            || model.blocked
            || (model.groups == 0 && conversation::links(&body).is_empty())
        {
            model = Conversation::default();
        }
        self.expanded.retain(|id| {
            model
                .items
                .iter()
                .any(|v| matches!(v, Item::Activity { id: i, .. } if i == id))
        });
        self.model = model;
    }
}

pub(crate) struct Panel {
    root: String,
    client: Option<Client>,
    state: Arc<Snapshot>,
    input: text_editor::Content,
    history_filter: String,
    expanded: HashSet<u64>,
    error: Option<String>,
    history: bool,
}

impl Panel {
    pub(crate) fn connected(&self) -> bool {
        self.client.is_some()
    }

    pub(crate) fn can_submit_shortcut(&self) -> bool {
        self.connected()
            && self.state.ready
            && !self.state.running
            && self.state.approval.is_none()
            && !self.input.text().trim().is_empty()
    }

    pub(crate) fn is_running(&self) -> bool {
        self.state.running
    }

    pub(crate) fn history_open(&self) -> bool {
        self.history
    }

    fn new(root: String) -> Self {
        Self {
            root,
            client: None,
            state: Arc::default(),
            input: text_editor::Content::new(),
            history_filter: String::new(),
            expanded: HashSet::new(),
            error: None,
            history: false,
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
        if self.state.thread_id != next.thread_id {
            self.expanded.clear()
        }
        self.expanded
            .retain(|id| next.entries.iter().any(|e| e.id == *id));
        self.state = next;
        true
    }
}

fn control(label: impl Into<String>, a: Action) -> iced::widget::Button<'static, Message> {
    button(text(label.into()).size(13))
        .padding([6, 10])
        .style(button::secondary)
        .on_press(Message::Codex(a))
}

fn bubble<'a>(value: &str, accent: Color) -> Element<'a, Message> {
    container(
        container(text(value.to_owned()).size(15))
            .padding([10, 14])
            .style(move |_| container::Style {
                background: Some(Color { a: 0.20, ..accent }.into()),
                border: iced::border::rounded(14),
                ..Default::default()
            }),
    )
    .align_right(Length::Fill)
    .into()
}

fn inline_rich_text<'a>(
    source: &str,
    size: f32,
    base_fg: Color,
    light: bool,
) -> Element<'a, Message> {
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
    let mut spans: Vec<iced::widget::text::Span<'a, (), iced::Font>> = Vec::new();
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
    rich_text::<(), Message, _, _>(spans).size(size).into()
}

fn highlighted_code_view<'a>(code: &str, lang_tag: &str, light: bool) -> Element<'a, Message> {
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
    let mut spans: Vec<iced::widget::text::Span<'a, (), iced::Font>> = Vec::new();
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
            spans.push(span(line[tok.range.clone()].to_owned()).color(Color::from_rgb8(r, g, b)));
            cursor = tok.range.end;
        }
        if cursor < line.len() {
            spans.push(span(line[cursor..].to_owned()).color(default_fg));
        }
    }
    rich_text::<(), Message, _, _>(spans)
        .size(13)
        .font(iced::Font::MONOSPACE)
        .into()
}

fn markdown_view<'a>(
    source: &str,
    base_fg: Color,
    dim_fg: Color,
    light: bool,
) -> Element<'a, Message> {
    let blocks = parse_markdown_blocks(source);
    if blocks.is_empty() {
        return text(source.to_owned())
            .size(15)
            .wrapping(text::Wrapping::WordOrGlyph)
            .into();
    }
    let mut col = column![].spacing(6).width(Length::Fill);
    for block in blocks {
        match block {
            MdBlock::Heading {
                level,
                text: heading,
            } => {
                let size = match level {
                    1 => 19.0,
                    2 => 17.0,
                    _ => 15.5,
                };
                col = col.push(inline_rich_text(&heading, size, base_fg, light));
            }
            MdBlock::Paragraph(body) => {
                col = col.push(inline_rich_text(&body, 15.0, base_fg, light));
            }
            MdBlock::Bullet(body) => {
                col = col.push(
                    container(inline_rich_text(&format!("• {body}"), 15.0, base_fg, light))
                        .padding(iced::Padding {
                            left: 8.0,
                            ..Default::default()
                        }),
                );
            }
            MdBlock::Task {
                checked,
                text: body,
            } => {
                let mark = if checked { "☑" } else { "☐" };
                col = col.push(
                    container(inline_rich_text(
                        &format!("{mark} {body}"),
                        15.0,
                        base_fg,
                        light,
                    ))
                    .padding(iced::Padding {
                        left: 8.0,
                        ..Default::default()
                    }),
                );
            }
            MdBlock::Ordered { marker, text: body } => {
                col = col.push(
                    container(inline_rich_text(
                        &format!("{marker} {body}"),
                        15.0,
                        base_fg,
                        light,
                    ))
                    .padding(iced::Padding {
                        left: 8.0,
                        ..Default::default()
                    }),
                );
            }
            MdBlock::Quote(body) => {
                col = col.push(
                    container(inline_rich_text(&body, 14.5, dim_fg, light))
                        .padding([6, 10])
                        .style(container::rounded_box),
                );
            }
            MdBlock::Code { lang, code } => {
                let label = if lang.is_empty() {
                    "code".to_owned()
                } else {
                    lang.clone()
                };
                let head = row![
                    text(label).size(12).color(dim_fg),
                    Space::new().width(Length::Fill),
                    control("复制代码", Action::Copy(code.clone())).style(button::text),
                ]
                .align_y(Alignment::Center);
                col = col.push(
                    container(column![head, highlighted_code_view(&code, &lang, light)].spacing(6))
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
                        text(lines.join("\n"))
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
    if !looks_diff {
        return text(content)
            .size(13)
            .font(iced::Font::MONOSPACE)
            .wrapping(text::Wrapping::WordOrGlyph)
            .into();
    }
    let mut col = column![].spacing(1);
    for line in content.lines().take(400) {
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
        parts.join("\n\n")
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
                    .filter(|s| s.allows_plain_file_preview() && s.observed_ssh_command().is_none())
                    .and_then(|s| s.cwd_cache.clone().or_else(|| s.cwd()))
                    .unwrap_or_default();
                self.codex_ide = Some(Panel::new(root));
            }
            Action::Close => {
                self.codex_ide = None;
                return Self::focus_terminal_input_widget();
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
                }
            }
            Action::Raw(owner, epoch)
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
                if reader.scope != Some(epoch) {
                    return Task::none();
                }
                match action {
                    Action::Raw(..) => reader.raw = !reader.raw,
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
                match other {
                    Action::Root(root) if !panel.connected() => panel.root = root,
                    Action::HistoryFilter(query) => panel.history_filter = query,
                    Action::Connect if !panel.connected() => {
                        panel.root = panel.root.trim().to_owned();
                        match Client::launch(Path::new(&panel.root)) {
                            Ok(c) => {
                                panel.state = c.snapshot();
                                panel.client = Some(c);
                                panel.error = None;
                            }
                            Err(e) => panel.error = Some(e),
                        }
                    }
                    Action::Reconnect => {
                        panel.client = None;
                        panel.root = panel.root.trim().to_owned();
                        match Client::launch(Path::new(&panel.root)) {
                            Ok(c) => {
                                panel.state = c.snapshot();
                                panel.client = Some(c);
                                panel.error = None;
                                panel.expanded.clear();
                                panel.history = false;
                            }
                            Err(e) => panel.error = Some(e),
                        }
                    }
                    Action::Disconnect => {
                        panel.client = None;
                        panel.state = Arc::default();
                        panel.expanded.clear();
                        panel.error = None;
                        panel.history = false;
                    }
                    Action::Edit(a) => panel.input.perform(a),
                    Action::Expand(id) => {
                        if !panel.expanded.insert(id) {
                            panel.expanded.remove(&id);
                        }
                    }
                    Action::Preview(id, path) => {
                        if panel
                            .state
                            .entries
                            .iter()
                            .any(|e| e.id == id && e.paths.contains(&path))
                        {
                            let root = panel.state.root.clone();
                            return self.preview_codex_path(Path::new(&root), &path);
                        }
                    }
                    Action::History => panel.history = !panel.history,
                    cmd => {
                        let Some(c) = &panel.client else {
                            return Task::none();
                        };
                        let result = match cmd {
                            Action::Send => c
                                .send(&panel.input.text())
                                .map(|_| panel.input = text_editor::Content::new()),
                            Action::Stop => c.interrupt(),
                            Action::Decide(t, b) => c.decide(t, b),
                            Action::New => c.new_thread(),
                            Action::Refresh => c.refresh_threads(),
                            Action::Older => c.load_older_turns(),
                            Action::Archive(ref id) => c.archive_thread(id),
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
                                            .or_else(|| panel.state.selected_effort.clone()),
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
        if r.model.items.is_empty()
            || r.model.blocked
            || sess.terminal.vt.screen.grid.rows() <= NATIVE_ROWS + 5
            || (sess.terminal.is_cursor_visible() && sess.cursor.0 < 7)
            || sess.terminal.inline_cli_scope_floor().is_none()
        {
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
            let mut transcript = column![].spacing(9).padding([6, 12]).width(Length::Fill);
            for item in &r.model.items {
                let mut paths = Vec::new();
                match item {
                    Item::User(q) => {
                        transcript = transcript.push(bubble(q, self.c_accent()));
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
                text(format!("{} 组活动", r.model.groups))
                    .size(12)
                    .color(self.c_text_dim()),
                Space::new().width(Length::Fill),
                toggle
            ]
            .align_y(Alignment::Center)
            .spacing(8);
            let bg = self.c_panel();
            let card = container(
                column![
                    head,
                    scrollable(transcript).anchor_bottom().height(Length::Fill)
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
            .height(Length::Fill);
            let card = if sess.terminal.is_cursor_visible() {
                let rows = sess.cursor.0.min(
                    sess.terminal
                        .vt
                        .screen
                        .grid
                        .rows()
                        .saturating_sub(NATIVE_ROWS),
                );
                card.height(Length::Fixed(
                    // The canvas head can place a fractional row above the clip.
                    // Leave one full extra line around a live native caret.
                    (rows.saturating_sub(1) as f32 * self.metrics.cell_h - 3.0).max(1.0),
                ))
            } else {
                card
            };
            column![
                opaque(card),
                Space::new().height(Length::Fixed(
                    self.metrics.cell_h * NATIVE_ROWS as f32 + self.metrics.padding
                ))
            ]
            .height(Length::Fill)
            .into()
        };
        stack![terminal, overlay].into()
    }

    pub(crate) fn codex_ide_view<'a>(&'a self, p: &'a Panel) -> Element<'a, Message> {
        let state = &p.state;
        let idle = state.ready && !state.running && state.approval.is_none();
        let disconnected = p.connected() && !state.ready && !state.running && state.error.is_some();
        let bg = self.c_panel();
        let light = (0.299 * bg.r + 0.587 * bg.g + 0.114 * bg.b) > 0.55;
        let base_fg = if light {
            Color::from_rgb8(30, 41, 59)
        } else {
            Color::from_rgb8(226, 232, 240)
        };
        let mut header = row![text("Codex IDE").size(19), Space::new().width(Length::Fill)]
            .align_y(Alignment::Center)
            .spacing(6);
        if p.connected() {
            if !state.models.is_empty() {
                let active_model = state
                    .selected_model
                    .as_deref()
                    .and_then(|id| state.models.iter().find(|m| m.id == id))
                    .unwrap_or(&state.models[0]);
                header = header.push(
                    control(format!("模型: {}", active_model.label), Action::CycleModel)
                        .on_press_maybe(idle.then_some(Message::Codex(Action::CycleModel))),
                );
                if !active_model.efforts.is_empty() {
                    let active_effort = state
                        .selected_effort
                        .as_deref()
                        .filter(|e| active_model.efforts.iter().any(|c| c == e))
                        .or(active_model.default_effort.as_deref())
                        .unwrap_or(&active_model.efforts[0]);
                    header = header.push(
                        control(format!("推理: {active_effort}"), Action::CycleEffort)
                            .on_press_maybe(idle.then_some(Message::Codex(Action::CycleEffort))),
                    );
                }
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
        let mut main = column![header]
            .spacing(12)
            .width(Length::Fill)
            .height(Length::Fill);
        if let Some(err) = p.error.as_ref().or(state.error.as_ref()) {
            main = main.push(text(err).size(13).style(text::danger));
        }
        if !p.connected() {
            main = main.push(
                container(
                    column![
                        text("连接本地项目").size(22),
                        text("使用本机 Codex CLI 的登录状态。Codex 可以修改工作区文件，需审批的操作将单独询问。").size(14),
                        text_input("/path/to/project", &p.root)
                            .on_input(|s| Message::Codex(Action::Root(s)))
                            .on_submit(Message::Codex(Action::Connect))
                            .size(15)
                            .padding(10),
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
            let mut status_row = row![
                text(format!("{}  ·  {}", state.status, state.root))
                    .size(13)
                    .color(self.c_text_dim()),
                Space::new().width(Length::Fill),
            ]
            .align_y(Alignment::Center)
            .spacing(8);
            if let Some(summary) = &state.token_summary {
                status_row = status_row.push(text(summary).size(12).color(self.c_text_dim()));
            }
            main = main.push(status_row);
            if let Some(summary) = &state.reasoning_summary {
                main = main.push(
                    text(format!("思考中 · {summary}"))
                        .size(12)
                        .color(self.c_text_dim()),
                );
            }
            if let Some(plan) = &state.active_plan {
                main = main.push(
                    container(
                        column![
                            text("当前计划").size(13).color(self.c_text_dim()),
                            text(plan).size(13).wrapping(text::Wrapping::WordOrGlyph),
                        ]
                        .spacing(4),
                    )
                    .padding([8, 12])
                    .width(Length::Fill)
                    .style(container::rounded_box),
                );
            }
            if p.history {
                let query = p.history_filter.trim().to_ascii_lowercase();
                let mut list = column![row![
                    text("最近的项目对话").size(14),
                    Space::new().width(Length::Fill),
                    text_input("筛选对话…", &p.history_filter)
                        .on_input(|s| Message::Codex(Action::HistoryFilter(s)))
                        .size(13)
                        .width(Length::Fixed(220.0))
                        .padding(6),
                ]
                .align_y(Alignment::Center)]
                .spacing(6);
                let visible: Vec<_> = state
                    .threads
                    .iter()
                    .filter(|t| {
                        query.is_empty()
                            || t.title.to_ascii_lowercase().contains(&query)
                            || t.id.to_ascii_lowercase().contains(&query)
                    })
                    .collect();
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
                        let active = state.thread_id.as_deref() == Some(t.id.as_str());
                        let label = if active {
                            format!("●  {}", t.title)
                        } else {
                            t.title.clone()
                        };
                        list = list.push(
                            row![
                                button(text(label).size(13))
                                    .padding([8, 12])
                                    .width(Length::Fill)
                                    .style(if active {
                                        button::primary
                                    } else {
                                        button::secondary
                                    })
                                    .on_press_maybe(
                                        idle.then_some(Message::Codex(Action::Resume(
                                            t.id.clone()
                                        )))
                                    ),
                                control("归档", Action::Archive(t.id.clone())).on_press_maybe(
                                    idle.then_some(Message::Codex(Action::Archive(t.id.clone())))
                                ),
                            ]
                            .spacing(6)
                            .align_y(Alignment::Center),
                        );
                    }
                }
                main = main.push(scrollable(list).height(Length::Fill));
            } else {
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
                if state.entries.is_empty() {
                    transcript = transcript.push(
                        text("在这个项目中开始对话，或从历史记录继续（Ctrl+Enter 发送 · Esc 中断/返回）。")
                            .size(15),
                    );
                }
                for e in &state.entries {
                    let block: Element<'_, Message> = match e.kind.as_str() {
                        "user" => bubble(&e.text, self.c_accent()),
                        "activity" => activity(
                            &e.text,
                            || e.details.clone(),
                            p.expanded.contains(&e.id),
                            Action::Expand(e.id),
                            true,
                        ),
                        _ => {
                            let label = if e.item_type == "plan" {
                                "Codex · 计划"
                            } else {
                                "Codex"
                            };
                            let display_text = prose(&e.text, &e.paths);
                            column![
                                row![
                                    text(label).size(12).color(self.c_text_dim()),
                                    Space::new().width(Length::Fill),
                                    control("复制", Action::Copy(e.text.clone()))
                                        .style(button::text),
                                ]
                                .align_y(Alignment::Center),
                                markdown_view(&display_text, base_fg, self.c_text_dim(), light),
                            ]
                            .spacing(4)
                            .into()
                        }
                    };
                    transcript = transcript.push(block);
                    if !e.paths.is_empty() && (e.kind != "activity" || p.expanded.contains(&e.id)) {
                        let mut chips = row![].spacing(6);
                        for path in &e.paths {
                            chips =
                                chips.push(file_button(path, Action::Preview(e.id, path.clone())));
                        }
                        transcript = transcript.push(chips.wrap());
                    }
                }
                main = main.push(scrollable(transcript).anchor_bottom().height(Length::Fill));
            }
            if let Some(approval) = &state.approval {
                let pending = state.approvals_pending.max(1);
                let heading = if pending > 1 {
                    format!("Codex 请求批准 · 1 / {pending}")
                } else {
                    "Codex 请求批准".into()
                };
                main = main.push(
                    container(
                        column![
                            text(heading).size(16),
                            scrollable(diff_or_mono_block(format_approval(approval)))
                                .height(Length::Fixed(130.0)),
                            row![
                                control("停止回合", Action::Stop).style(button::danger),
                                Space::new().width(Length::Fill),
                                control("拒绝", Action::Decide(approval.token, false)),
                                control("仅允许这一次", Action::Decide(approval.token, true))
                                    .style(button::primary)
                            ]
                            .spacing(8)
                        ]
                        .spacing(7),
                    )
                    .padding(12)
                    .style(container::rounded_box),
                );
            } else {
                let can_send = state.ready && !p.input.text().trim().is_empty();
                let action = if state.running {
                    control("停止", Action::Stop).style(button::danger)
                } else {
                    button(text("发送").size(14))
                        .padding([8, 16])
                        .style(button::primary)
                        .on_press_maybe(can_send.then_some(Message::Codex(Action::Send)))
                };
                main = main.push(
                    row![
                        text_editor(&p.input)
                            .placeholder("询问代码或描述要完成的修改…（Ctrl+Enter 发送）")
                            .size(15)
                            .height(Length::Fixed(84.))
                            .on_action(|a| Message::Codex(Action::Edit(a))),
                        action
                    ]
                    .spacing(10)
                    .align_y(Alignment::End),
                );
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
        t.process_input(b"\x1b[27;1HWould you like to run this command?");
        r.last = None;
        r.capture(&t);
        assert!(r.model.items.is_empty());
        t.set_inline_cli_launch(false);
        r.capture(&t);
        assert_eq!(r.scope, None);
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
}
