//! 命令面板模块。Ctrl+Shift+P 打开可模糊搜索的动作列表。
#[path = "../vendor/palette_viewport.rs"]
pub(crate) mod viewport;
use crate::keybindings::{KeyBindings, ShortcutFilter, ShortcutFilters};
use crate::review_text::{bound_input_line, contains_spoofing_or_replacement};
use fuzzy_matcher::skim::SkimMatcherV2;
use fuzzy_matcher::FuzzyMatcher;
use jterm_core::keybindings::Chord;

/// One-line overlay query budget, shared with the workflow and history
/// pickers so a paste cannot grow the iced field and the fuzzy haystack
/// without bound.
pub(crate) const MAX_PALETTE_QUERY_BYTES: usize = jterm_core::workflows::MAX_PICKER_QUERY_BYTES;

/// 面板可分发的动作，每一项都 1:1 对应一个已有的 frost 操作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteAction {
    GreetCompanion,
    EvaAsk,
    EvaExplainSelection,
    EvaNeedsYou,
    EvaPauseCloud,
    RemoteDesktop,
    NewTab,
    NewTabMode(crate::config::TerminalMode),
    CloseTab,
    NextTab,
    PrevTab,
    RecentTab,
    Copy,
    QuickSelect,
    Paste,
    OpenSearch,
    OpenSearchReplace,
    SplitVertical,
    SplitHorizontal,
    FocusPaneLeft,
    FocusPaneRight,
    FocusPaneUp,
    FocusPaneDown,
    ResizePaneLeft,
    ResizePaneRight,
    ResizePaneUp,
    ResizePaneDown,
    ClosePane,
    ZoomPane,
    SwapPanes,
    EqualizePanes,
    ToggleSidebar,
    CopyDirectory,
    WallpaperToggle,
    WallpaperShow,
    WallpaperHide,
    WallpaperSet(crate::welcome_scene::WelcomeTheme),
    WallpaperMotion,
    WallpaperNext,
    WallpaperPrevious,
    ToggleAgent,
    ToggleAiChats,
    AskAiGenerate,
    ToggleTasks,
    AgentSessions,
    ShowCodexCli,
    ShowCodexIde,
    OpenSettings,
    QuickTabSwitch,
    QuickPaneSwitch,
    OpenHelp,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    OpacityIncrease,
    OpacityDecrease,
    ScrollToTop,
    ScrollToBottom,
    PromptJumpPrev,
    PromptJumpNext,
    CopyLastOutput,
    BlockJumpFirstFailed,
    BlockJumpPrevFailed,
    BlockJumpNextFailed,
    BlockCopyCommand,
    BlockCopyOutput,
    BlockRecallCommand,
    BlockSelectAll,
    BlockClear,
    BlockUndoClear,
    BlockSelectPrev,
    BlockSelectNext,
    BlockReinputSelectedCommands,
    BlockCopyBlock,
    BlockCopyMarkdown,
    BlockExportSessionMarkdown,
    BlockExportSessionJson,
    BlockCompareSelected,
    BlockComparePrevious,
    BlockExportSelectedMarkdown,
    BlockExportSelectedJson,
    BlockSearch,
    BlockToggleBookmark,
    BlockJumpPrevBookmark,
    BlockJumpNextBookmark,
    BlockFixWithAgent,
    BlockExplainWithAgent,
    BlockRetryFailed,
    BlockToggleCollapse,
    CommandHistory,
    OpenWorkflows,
    ClearScreen,
    InstallJsh,
    LaunchCodex,
    LaunchAgy,
    ResumeCodex,
    ResumeAgy,
    LaunchClaude,
    LaunchOpenCode,
    LaunchKimi,
}

impl PaletteAction {
    fn opens_cli_tab(self) -> bool {
        matches!(
            self,
            Self::LaunchCodex
                | Self::LaunchAgy
                | Self::ResumeCodex
                | Self::ResumeAgy
                | Self::LaunchClaude
                | Self::LaunchOpenCode
                | Self::LaunchKimi
        )
    }

    pub(crate) fn accepts_source(self, opening: Option<usize>, active: Option<usize>) -> bool {
        // A shell can exit while the palette is open. Only window-level
        // controls may still run after focus moves to a different session.
        (opening.is_some() && opening == active)
            || matches!(
                self,
                Self::OpenHelp
                    | Self::OpenSettings
                    | Self::QuickTabSwitch
                    | Self::QuickPaneSwitch
                    | Self::WallpaperToggle
                    | Self::WallpaperShow
                    | Self::WallpaperHide
                    | Self::WallpaperSet(_)
                    | Self::WallpaperMotion
                    | Self::WallpaperNext
                    | Self::WallpaperPrevious
                    | Self::ToggleSidebar
                    | Self::ToggleTasks
                    | Self::ToggleAiChats
                    | Self::AgentSessions
                    | Self::EvaNeedsYou
                    | Self::EvaPauseCloud
                    | Self::ZoomIn
                    | Self::ZoomOut
                    | Self::ZoomReset
                    | Self::OpacityIncrease
                    | Self::OpacityDecrease
            )
    }
}

/// 面板中的一条命令项（展示信息 + 关联动作）。
#[derive(Clone, Copy, Debug)]
pub struct PaletteItem {
    pub name: &'static str,
    pub description: &'static str,
    /// The configurable command this item runs, spelled exactly as the
    /// keybindings table spells it (`keybindings::Command`'s `Display` id).
    ///
    /// `Some` means the chord shown beside the row is read from the live
    /// binding table, so a rebound or unbound command reads correctly. The
    /// shipped defaults used to be baked in here as strings, which made this
    /// panel — whose whole job is to teach the keyboard — the surface most
    /// likely to be lying to a user who had configured one.
    pub binding: Option<&'static str>,
    /// Fallback hint for the entries that have no bindable command at all:
    /// the non-configurable app chrome resolved by `chrome_shortcut`, and the
    /// actions that are palette-only. Never used when `binding` is `Some`.
    pub shortcut: &'static str,
    pub action: PaletteAction,
}

impl PaletteItem {
    fn shortcuts(&self, bindings: &KeyBindings) -> Vec<Chord> {
        if let Some(id) = self.binding {
            return bindings.all_chords_for(id).collect();
        }
        // Explicit bindings run before the fixed chrome and scroll handlers.
        if self.shortcut.is_empty() || bindings.get_command(self.shortcut).is_some() {
            return Vec::new();
        }
        jterm_core::keybindings::parse(self.shortcut)
            .into_iter()
            .collect()
    }

    #[cfg(test)]
    fn shortcut_label(&self, bindings: &KeyBindings) -> Option<String> {
        ShortcutFilters::default().label(&self.shortcuts(bindings))
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum MatchFormat {
    Lines,
    Json,
    Paths,
    FileNames,
    Directories,
    Args,
    Locations,
}

impl MatchFormat {
    pub(crate) fn copy(self, picker: &crate::quick_select::QuickSelect) -> Option<String> {
        match self {
            Self::Lines => picker.copy_all(),
            Self::Json => picker.copy_json(),
            Self::Paths => picker.copy_paths(),
            Self::FileNames => picker.copy_file_names(),
            Self::Directories => picker.copy_directories(),
            Self::Args => picker.copy_args(),
            Self::Locations => picker.copy_locations(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum MarkAction {
    /// Position in the current filtered list (keyboard).
    ToggleAt(usize),
    /// Stable snapshot row, still required to be visible (pointer).
    ToggleRow(usize),
    ToggleVisible,
    ToggleReview,
    Clear,
}

/// 命令面板状态。
pub struct PaletteState {
    pub(crate) viewport: std::cell::RefCell<viewport::Viewport>,
    epoch: std::sync::Arc<()>,
    // Refresh replaces result gestures without retiring the query editor.
    quick_epoch: std::sync::Arc<()>,
    // A visible row remains the same across edits, but the target of a
    // bulk action or the meaning of a checkbox may have changed.
    quick_revision: std::sync::Arc<()>,
    // Rejected edits leave the old text visible. F5 must not re-enable
    // copying those results before the next accepted edit.
    input_rejected: bool,
    opening_paste: Option<std::sync::Arc<()>>,
    greeting_target: Option<usize>,
    pub(crate) quick_select: Option<crate::quick_select::QuickSelect>,
    pub is_open: bool,
    query: String,
    shortcut_filter: ShortcutFilters,
    command_error: Option<&'static str>,
    /// 当前过滤结果中的高亮位置。
    pub selected: usize,
    all: Vec<PaletteItem>,
    // Stable semantic row identities; filtering/navigation never rotates them.
    row_identities: Vec<std::sync::Arc<()>>,
    matcher: SkimMatcherV2,
    search: Vec<CommandSearch>,
    filtered_indices: Vec<usize>,
    #[cfg(test)]
    rebuild_count: usize,
    /// Most-recent-first list of actions the user has executed. Drives the
    /// empty-query order so frequent commands surface first. Capped to 16.
    mru: Vec<PaletteAction>,
}

// Prefer the words the user can see in a compact palette. If a description
// supplies some of the terms, more matches in the title still rank higher.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CommandRank {
    Fuzzy(i64),
    Terms(usize),
    NamePhrase,
    NameWord,
    Initials(i64),
    NamePrefix,
    ExactName,
    Preferred,
}

struct CommandSearch {
    text: String,
    folded: String,
    initials: String,
    rank: Option<CommandRank>,
    shortcuts: Vec<Chord>,
}

impl CommandSearch {
    fn new(item: &PaletteItem, bindings: &KeyBindings) -> Self {
        // Skim's smart-case mode needs the original capitals for e.g. FR.
        let text = format!("{} {}", item.name, item.description);
        let folded = text.to_ascii_lowercase();
        let initials = folded[..item.name.len()]
            .split_ascii_whitespace()
            .filter_map(|word| word.chars().next())
            .collect();
        Self {
            text,
            folded,
            initials,
            rank: None,
            shortcuts: item.shortcuts(bindings),
        }
    }

    fn literal_rank(
        &self,
        name_len: usize,
        query: &str,
        words: &[&str],
        smart_case: bool,
    ) -> Option<CommandRank> {
        // ASCII folding preserves the byte offsets of the original title.
        let name = &self.folded[..name_len];
        if name == query {
            return Some(CommandRank::ExactName);
        }
        if name
            .strip_prefix(query)
            .is_some_and(|rest| !smart_case || rest.starts_with(' '))
        {
            return Some(CommandRank::NamePrefix);
        }
        // Match "IDE" as a word before considering the "ide" in Sidebar.
        if words.len() == 1 && name.split_ascii_whitespace().any(|word| word == query) {
            return Some(CommandRank::NameWord);
        }
        if smart_case {
            return None;
        }
        if name.contains(query) {
            return Some(CommandRank::NamePhrase);
        }
        let mut title_hits = 0;
        for &word in words {
            if name.contains(word) {
                title_hits += 1;
            } else if !self.folded[name_len..].contains(word) {
                return None;
            }
        }
        Some(CommandRank::Terms(title_hits))
    }
}

impl Default for PaletteState {
    fn default() -> Self {
        Self::new()
    }
}

// Only complete phrases promote an existing command. Name the visible
// split layout, since toolkit axis names differ across the terminal family.
fn chinese_terminal_action(query: &str) -> Option<PaletteAction> {
    if let Some(show) = crate::welcome_scene::WelcomeTheme::visibility_query(query) {
        return Some(if show {
            PaletteAction::WallpaperShow
        } else {
            PaletteAction::WallpaperHide
        });
    }
    if query.is_ascii() {
        return None;
    }
    let text = query.replace([' ', '　'], "");
    let text = text.strip_prefix('>').unwrap_or(&text);
    match text {
        "快速选择" | "快速提取" | "提取路径" | "复制路径" => {
            Some(PaletteAction::QuickSelect)
        }
        "查找文本" | "查找终端" | "搜索终端" | "终端查找" | "终端搜索" => {
            Some(PaletteAction::OpenSearch)
        }
        "查找替换" | "查找并替换" | "搜索替换" => {
            Some(PaletteAction::OpenSearchReplace)
        }
        "跨块搜索" | "跨块查找" | "搜索命令块" | "查找命令块" => {
            Some(PaletteAction::BlockSearch)
        }
        "命令历史" | "历史命令" | "搜索命令历史" | "查找历史命令" => {
            Some(PaletteAction::CommandHistory)
        }
        "复制上次输出" | "复制上条命令输出" => Some(PaletteAction::CopyLastOutput),
        "复制块命令" | "复制命令行" => Some(PaletteAction::BlockCopyCommand),
        "复制块输出" | "复制命令块输出" => Some(PaletteAction::BlockCopyOutput),
        "切换书签" | "切换命令块书签" => Some(PaletteAction::BlockToggleBookmark),
        "切换输出折叠" | "切换命令块折叠" => Some(PaletteAction::BlockToggleCollapse),
        "第一个失败块" | "首个失败命令块" => Some(PaletteAction::BlockJumpFirstFailed),
        "上一个失败块" | "上一个失败命令块" => {
            Some(PaletteAction::BlockJumpPrevFailed)
        }
        "下一个失败块" | "下一个失败命令块" => {
            Some(PaletteAction::BlockJumpNextFailed)
        }
        "上一个书签" | "上一书签" => Some(PaletteAction::BlockJumpPrevBookmark),
        "下一个书签" | "下一书签" => Some(PaletteAction::BlockJumpNextBookmark),
        "比较命令块" | "对比命令块" | "对比选中输出" => {
            Some(PaletteAction::BlockCompareSelected)
        }
        "对比上次输出" | "比较上次输出" | "与上次运行对比" | "与上次运行比较" => {
            Some(PaletteAction::BlockComparePrevious)
        }
        "工作流" | "打开工作流" => Some(PaletteAction::OpenWorkflows),
        "快捷键" | "键盘快捷键" | "快捷键列表" => Some(PaletteAction::OpenHelp),
        "切换标签" | "切换标签页" => Some(PaletteAction::QuickTabSwitch),
        "切换窗格" | "查找窗格" => Some(PaletteAction::QuickPaneSwitch),
        "新建标签" | "新建标签页" | "新标签页" => Some(PaletteAction::NewTab),
        "上一个标签" | "上一个标签页" | "上一标签页" => {
            Some(PaletteAction::PrevTab)
        }
        "下一个标签" | "下一个标签页" | "下一标签页" => {
            Some(PaletteAction::NextTab)
        }
        "最近标签" | "最近标签页" | "切回标签页" => Some(PaletteAction::RecentTab),
        "左右分屏" | "左右拆分" | "左右分栏" => Some(PaletteAction::SplitVertical),
        "上下分屏" | "上下拆分" | "上下分栏" => Some(PaletteAction::SplitHorizontal),
        "缩放窗格" | "缩放分屏" | "最大化窗格" => Some(PaletteAction::ZoomPane),
        "交换窗格" | "交换分屏" => Some(PaletteAction::SwapPanes),
        "均分窗格" | "均分分屏" => Some(PaletteAction::EqualizePanes),
        "切换侧栏" | "切换侧边栏" => Some(PaletteAction::ToggleSidebar),
        "复制当前目录" | "复制工作目录" | "复制目录" => {
            Some(PaletteAction::CopyDirectory)
        }
        "切换壁纸" | "切换工作区壁纸" => Some(PaletteAction::WallpaperToggle),
        "切换壁纸动画" | "壁纸动画" => Some(PaletteAction::WallpaperMotion),
        "下一张壁纸" | "下一个壁纸" => Some(PaletteAction::WallpaperNext),
        "上一张壁纸" | "上一个壁纸" => Some(PaletteAction::WallpaperPrevious),
        "滚动到顶部" | "滚到顶部" => Some(PaletteAction::ScrollToTop),
        "滚动到底部" | "滚到底部" => Some(PaletteAction::ScrollToBottom),
        "上一个提示符" | "上一提示符" => Some(PaletteAction::PromptJumpPrev),
        "下一个提示符" | "下一提示符" => Some(PaletteAction::PromptJumpNext),
        "放大字体" | "增大字号" | "字体放大" => Some(PaletteAction::ZoomIn),
        "缩小字体" | "减小字号" | "字体缩小" => Some(PaletteAction::ZoomOut),
        "重置字体" | "重置字号" | "恢复字号" => Some(PaletteAction::ZoomReset),
        "设置" | "打开设置" | "终端设置" => Some(PaletteAction::OpenSettings),
        _ => None,
    }
}

fn command_text(query: &str) -> &str {
    let query = query.trim_matches(' ');
    query
        .strip_prefix('>')
        .unwrap_or(query)
        .trim_start_matches(' ')
}

fn binding_query(query: &str) -> Option<(&str, &str)> {
    command_text(query).split_once([':', '：'])
}

fn shortcut_field(word: &str) -> Option<(bool, &str)> {
    let stripped = word.strip_prefix(['-', '－']);
    let word = stripped.unwrap_or(word);
    let (field, value) = word.split_once([':', '：'])?;
    (field.eq_ignore_ascii_case("key")
        || field.eq_ignore_ascii_case("shortcut")
        || field == "快捷键")
        .then_some((stripped.is_some(), value))
}

fn has_shortcut_field(text: &str) -> bool {
    command_text(text)
        .split([' ', '　'])
        .any(|word| shortcut_field(word).is_some())
}

/// Leave the usual name, alias or command ID query to determine rank.
/// A malformed exclusion must never fall through to fuzzy search.
fn shortcut_query(query: &str) -> Result<Option<(ShortcutFilters, String)>, &'static str> {
    let text = command_text(query);
    let mut filters = ShortcutFilters::default();
    for (negative, value) in text.split_ascii_whitespace().filter_map(shortcut_field) {
        let filter =
            ShortcutFilter::parse(value).ok_or("Try key:ctrl -key:alt, key:f or key:unbound")?;
        if negative {
            filters.excluded.push(filter);
        } else if filters.required.replace(filter).is_some() {
            return Err("Use one key: filter and repeat -key: to exclude shortcuts");
        }
    }
    if !filters.active() {
        return Ok(None);
    }
    let terms = text
        .split_ascii_whitespace()
        .filter(|word| shortcut_field(word).is_none())
        .collect::<Vec<_>>()
        .join(" ");
    Ok(Some((filters, terms)))
}

// An IME can commit a whole phrase with ideographic spaces. Normalize
// only recognized local commands and ID namespaces. Never apply this
// substitution to prompts, Quick Select values or other Unicode controls.
fn terminal_query(query: &str, items: &[PaletteItem]) -> String {
    if query.len() <= MAX_PALETTE_QUERY_BYTES && query.contains('　') {
        let normalized = query.replace('　', " ");
        if chinese_terminal_action(&normalized).is_some()
            || crate::welcome_scene::WelcomeTheme::palette_query(&normalized).is_some()
            || has_shortcut_field(&normalized)
            || binding_query(&normalized).is_some_and(|(namespace, _)| {
                items.iter().any(|item| {
                    item.binding
                        .and_then(|id| id.split_once(':'))
                        .is_some_and(|(name, _)| name.eq_ignore_ascii_case(namespace))
                })
            })
        {
            return bound_input_line(&normalized, MAX_PALETTE_QUERY_BYTES);
        }
    }
    bound_input_line(query, MAX_PALETTE_QUERY_BYTES)
}

// A short, explicit CLI query can put the provider before or after
// the action. Avoid letting a word in a resume description outrank
// the requested new session.
fn preferred_cli_action(query: &str) -> Option<PaletteAction> {
    if query.chars().any(char::is_control) {
        return None;
    }
    // A Chinese verb can touch either end of the product name. Move only
    // one verb to the front so the exact grammar still rejects extra words.
    let text = query.trim_matches(' ');
    let (verb, rest) = [
        ("打开", "open"),
        ("新建", "new"),
        ("恢复", "resume"),
        ("继续", "resume"),
    ]
    .into_iter()
    .find_map(|(word, verb)| {
        text.strip_prefix(word)
            .or_else(|| text.strip_suffix(word))
            .map(|rest| (Some(verb), rest))
    })
    .unwrap_or((None, text));
    let mut words = verb.into_iter().chain(rest.split_ascii_whitespace());
    let first = words.next()?;
    let second = words.next().unwrap_or("");
    let third = words.next();
    if words.next().is_some() {
        return None;
    }
    let (provider, action) = match (first, second, third) {
        ("codex", "resume", Some("--last")) => return Some(PaletteAction::ResumeCodex),
        ("codex", "ide", None) | ("open", "codex", Some("ide")) => {
            return Some(PaletteAction::ShowCodexIde)
        }
        ("new" | "open" | "resume" | "continue", provider, None | Some("cli")) => (provider, first),
        (provider, "cli", action) => (provider, action.unwrap_or("")),
        (provider, action, None) => (provider, action),
        _ => return None,
    };
    match (provider, action) {
        ("codex", "" | "sidebar") => Some(PaletteAction::ShowCodexCli),
        ("codex", "new" | "open") => Some(PaletteAction::LaunchCodex),
        ("claude", "new" | "open") => Some(PaletteAction::LaunchClaude),
        ("opencode", "new" | "open") => Some(PaletteAction::LaunchOpenCode),
        ("kimi", "new" | "open") => Some(PaletteAction::LaunchKimi),
        ("codex", "resume" | "continue" | "--last") => Some(PaletteAction::ResumeCodex),
        ("agy" | "antigravity", "" | "new" | "open") => Some(PaletteAction::LaunchAgy),
        ("agy" | "antigravity", "resume" | "continue" | "--continue") => {
            Some(PaletteAction::ResumeAgy)
        }
        _ => None,
    }
}

impl PaletteState {
    pub fn new() -> Self {
        Self::with_bindings(&KeyBindings::default_bindings())
    }

    pub(crate) fn with_bindings(bindings: &KeyBindings) -> Self {
        let mut all = vec![
            PaletteItem {
                name: "New Tab",
                description: "Open a new terminal tab",
                binding: Some("session:new"),
                shortcut: "",
                action: PaletteAction::NewTab,
            },
            PaletteItem {
                name: "New Shell tab",
                description: "Open a local Shell tab without changing the new-tab default",
                binding: Some("session:new_shell"),
                shortcut: "",
                action: PaletteAction::NewTabMode(crate::config::TerminalMode::Shell),
            },
            PaletteItem {
                name: "New Block tab",
                description: "Open a local Block tab without changing the new-tab default",
                binding: Some("session:new_block"),
                shortcut: "",
                action: PaletteAction::NewTabMode(crate::config::TerminalMode::Block),
            },
            PaletteItem {
                name: "New Unified tab",
                description: "Open a local Unified tab without changing the new-tab default",
                binding: Some("session:new_unified"),
                shortcut: "",
                action: PaletteAction::NewTabMode(crate::config::TerminalMode::Unified),
            },
            PaletteItem {
                name: "New Chat tab",
                description: "Open a local Chat tab without changing the new-tab default",
                binding: Some("session:new_chat"),
                shortcut: "",
                action: PaletteAction::NewTabMode(crate::config::TerminalMode::Chat),
            },
            PaletteItem {
                name: "Close Tab",
                description: "Close the current tab",
                binding: Some("session:close"),
                shortcut: "",
                action: PaletteAction::CloseTab,
            },
            PaletteItem {
                name: "Next Tab",
                description: "Switch to the next tab",
                binding: Some("session:next"),
                shortcut: "",
                action: PaletteAction::NextTab,
            },
            PaletteItem {
                name: "Previous Tab",
                description: "Switch to the previous tab",
                binding: Some("session:prev"),
                shortcut: "",
                action: PaletteAction::PrevTab,
            },
            PaletteItem {
                name: "Switch to Last Used Tab",
                description: "Return to the most recently visited other tab",
                binding: Some("session:recent"),
                shortcut: "",
                action: PaletteAction::RecentTab,
            },
            PaletteItem {
                name: "Copy",
                description: "Copy selected text to the clipboard",
                binding: Some("edit:copy"),
                shortcut: "",
                action: PaletteAction::Copy,
            },
            PaletteItem {
                name: "Quick Select",
                description: "Copy paths, URLs, addresses, hashes and UUIDs from this pane",
                binding: Some("edit:quick_select"),
                shortcut: "",
                action: PaletteAction::QuickSelect,
            },
            PaletteItem {
                name: "Paste",
                description: "Paste from the clipboard",
                binding: Some("edit:paste"),
                shortcut: "",
                action: PaletteAction::Paste,
            },
            PaletteItem {
                name: "Find",
                description: "Open the search overlay",
                binding: Some("search:open"),
                shortcut: "",
                action: PaletteAction::OpenSearch,
            },
            PaletteItem {
                name: "Find & Replace",
                description: "Search-and-replace the current selection (clipboard or prompt)",
                binding: Some("search:replace:toggle"),
                shortcut: "",
                action: PaletteAction::OpenSearchReplace,
            },
            PaletteItem {
                name: "Split Right",
                description: "Add a pane beside the focused one (left | right)",
                binding: Some("terminal:split_vertical"),
                shortcut: "",
                action: PaletteAction::SplitVertical,
            },
            PaletteItem {
                name: "Split Down",
                description: "Add a pane below the focused one (top / bottom)",
                binding: Some("terminal:split_horizontal"),
                shortcut: "",
                action: PaletteAction::SplitHorizontal,
            },
            PaletteItem {
                name: "Focus Pane Left",
                description: "Move keyboard focus to the pane on the left",
                binding: Some("pane:focus_left"),
                shortcut: "",
                action: PaletteAction::FocusPaneLeft,
            },
            PaletteItem {
                name: "Focus Pane Right",
                description: "Move keyboard focus to the pane on the right",
                binding: Some("pane:focus_right"),
                shortcut: "",
                action: PaletteAction::FocusPaneRight,
            },
            PaletteItem {
                name: "Focus Pane Up",
                description: "Move keyboard focus to the pane above",
                binding: Some("pane:focus_up"),
                shortcut: "",
                action: PaletteAction::FocusPaneUp,
            },
            PaletteItem {
                name: "Focus Pane Down",
                description: "Move keyboard focus to the pane below",
                binding: Some("pane:focus_down"),
                shortcut: "",
                action: PaletteAction::FocusPaneDown,
            },
            PaletteItem {
                name: "Resize Pane Left",
                description: "Move the split divider to the left",
                binding: Some("pane:resize_left"),
                shortcut: "",
                action: PaletteAction::ResizePaneLeft,
            },
            PaletteItem {
                name: "Resize Pane Right",
                description: "Move the split divider to the right",
                binding: Some("pane:resize_right"),
                shortcut: "",
                action: PaletteAction::ResizePaneRight,
            },
            PaletteItem {
                name: "Resize Pane Up",
                description: "Move the split divider upward",
                binding: Some("pane:resize_up"),
                shortcut: "",
                action: PaletteAction::ResizePaneUp,
            },
            PaletteItem {
                name: "Resize Pane Down",
                description: "Move the split divider downward",
                binding: Some("pane:resize_down"),
                shortcut: "",
                action: PaletteAction::ResizePaneDown,
            },
            PaletteItem {
                name: "Zoom Pane",
                description: "Temporarily expand the focused pane to full size",
                binding: Some("pane:zoom_toggle"),
                shortcut: "",
                action: PaletteAction::ZoomPane,
            },
            PaletteItem {
                name: "Swap Panes",
                description: "Exchange the focused pane with the next one",
                binding: Some("pane:swap"),
                shortcut: "",
                action: PaletteAction::SwapPanes,
            },
            PaletteItem {
                name: "Equalize Panes",
                description: "Reset every pane divider to an even split",
                binding: Some("pane:equalize"),
                shortcut: "",
                action: PaletteAction::EqualizePanes,
            },
            PaletteItem {
                name: "Close Focused Pane",
                description: "Close the current pane, or its tab when unsplit",
                binding: Some("terminal:close_pane"),
                shortcut: "",
                action: PaletteAction::ClosePane,
            },
            PaletteItem {
                name: "Copy current directory",
                description: "Copy the focused local session directory using Session context privacy rules",
                binding: Some("edit:copy_directory"),
                shortcut: "",
                action: PaletteAction::CopyDirectory,
            },
            PaletteItem {
                name: "Toggle workspace wallpaper",
                description: "Show or hide the current wallpaper behind terminal sessions",
                binding: Some("wallpaper:toggle"),
                shortcut: "",
                action: PaletteAction::WallpaperToggle,
            },
            PaletteItem {
                name: "Show wallpaper",
                description: "Show the workspace wallpaper without changing the scene or motion preference · 显示壁纸",
                binding: Some("wallpaper:show"),
                shortcut: "",
                action: PaletteAction::WallpaperShow,
            },
            PaletteItem {
                name: "Hide wallpaper",
                description: "Hide the workspace wallpaper without changing the scene or motion preference · 隐藏壁纸",
                binding: Some("wallpaper:hide"),
                shortcut: "",
                action: PaletteAction::WallpaperHide,
            },
            PaletteItem {
                name: "Toggle wallpaper animation",
                description: "Pause or resume wallpaper motion while keeping the background visible",
                binding: Some("wallpaper:motion"),
                shortcut: "",
                action: PaletteAction::WallpaperMotion,
            },
            PaletteItem {
                name: "Next wallpaper",
                description: "Choose the next scene and enable the workspace wallpaper",
                binding: Some("wallpaper:next"),
                shortcut: "",
                action: PaletteAction::WallpaperNext,
            },
            PaletteItem {
                name: "Previous wallpaper",
                description: "Choose the previous scene and enable the workspace wallpaper",
                binding: Some("wallpaper:previous"),
                shortcut: "",
                action: PaletteAction::WallpaperPrevious,
            },
            PaletteItem {
                name: "Toggle Sidebar",
                description: "Show or hide the tabs and files sidebar",
                binding: Some("sidebar:toggle"),
                shortcut: "",
                action: PaletteAction::ToggleSidebar,
            },
            PaletteItem {
                name: "Toggle AI Agent",
                description: "Open or close the AI agent panel (per-command approval)",
                binding: Some("agent:toggle"),
                shortcut: "",
                action: PaletteAction::ToggleAgent,
            },
            PaletteItem {
                name: "AI Chats",
                description: "Open or close the persistent AI chats library",
                // Rendered in jterm_core's frozen display order
                // (Ctrl+Shift+Alt+Super), the same string forge shows for the
                // same panel — one chord must not read as two.
                binding: Some("ai_chat:toggle"),
                shortcut: "",
                action: PaletteAction::ToggleAiChats,
            },
            PaletteItem {
                name: "Ask AI: Generate Command",
                description: "Draft a shell command from a natural-language request; inserted for review, never runs automatically",
                binding: None,
                shortcut: "",
                action: PaletteAction::AskAiGenerate,
            },
            PaletteItem {
                name: "Show Codex CLI conversations",
                description: "Focus sidebar search for Codex sessions with the current project and activity filters",
                binding: Some("agent_workspace:codex"),
                shortcut: "",
                action: PaletteAction::ShowCodexCli,
            },
            PaletteItem {
                name: "Show Codex IDE",
                description: "Choose a local project or return to the open conversation",
                binding: Some("codex_ide:show"),
                shortcut: "",
                action: PaletteAction::ShowCodexIde,
            },
            PaletteItem {
                name: "Agent Sessions: Resume Codex / Claude",
                description: "Search all projects, inspect recent activity, and resume a session in a new tab",
                binding: Some("agent:sessions"),
                shortcut: "",
                action: PaletteAction::AgentSessions,
            },
            PaletteItem {
                name: "Toggle Tasks Dashboard",
                description: "Show or hide the experimental agent tasks panel",
                binding: Some("task:toggle"),
                shortcut: "",
                action: PaletteAction::ToggleTasks,
            },
            PaletteItem {
                name: "Settings",
                description: "Open terminal appearance and behavior settings",
                binding: Some("config:toggle"),
                shortcut: "",
                action: PaletteAction::OpenSettings,
            },
            PaletteItem {
                name: "Switch Tab",
                description: "Fuzzy-find and switch to an open tab",
                binding: None,
                shortcut: "Ctrl+Shift+L",
                action: PaletteAction::QuickTabSwitch,
            },
            PaletteItem {
                name: "Switch Pane",
                description: "Find a pane by title across all open tabs",
                binding: None,
                shortcut: "",
                action: PaletteAction::QuickPaneSwitch,
            },
            PaletteItem {
                name: "Keyboard Shortcuts",
                description: "Show the built-in shortcut reference",
                binding: None,
                shortcut: "Ctrl+Shift+/",
                action: PaletteAction::OpenHelp,
            },
            PaletteItem {
                name: "Zoom In",
                description: "Increase terminal font size",
                binding: Some("font:zoom_in"),
                shortcut: "",
                action: PaletteAction::ZoomIn,
            },
            PaletteItem {
                name: "Zoom Out",
                description: "Decrease terminal font size",
                binding: Some("font:zoom_out"),
                shortcut: "",
                action: PaletteAction::ZoomOut,
            },
            PaletteItem {
                name: "Reset Zoom",
                description: "Restore the default terminal font size",
                binding: Some("font:zoom_reset"),
                shortcut: "",
                action: PaletteAction::ZoomReset,
            },
            PaletteItem {
                name: "Increase Opacity",
                description: "Make the window background more opaque",
                binding: Some("opacity:increase"),
                shortcut: "",
                action: PaletteAction::OpacityIncrease,
            },
            PaletteItem {
                name: "Decrease Opacity",
                description: "Make the window background more transparent",
                binding: Some("opacity:decrease"),
                shortcut: "",
                action: PaletteAction::OpacityDecrease,
            },
            PaletteItem {
                name: "Scroll to Top",
                description: "Jump to the top of the scrollback",
                binding: None,
                shortcut: "Shift+Home",
                action: PaletteAction::ScrollToTop,
            },
            PaletteItem {
                name: "Scroll to Bottom",
                description: "Jump to the live view",
                binding: None,
                shortcut: "Shift+End",
                action: PaletteAction::ScrollToBottom,
            },
            PaletteItem {
                name: "Previous Prompt",
                description: "Scroll to the previous shell prompt (OSC 133)",
                binding: Some("terminal:prompt_prev"),
                shortcut: "",
                action: PaletteAction::PromptJumpPrev,
            },
            PaletteItem {
                name: "Next Prompt",
                description: "Scroll to the next shell prompt (OSC 133)",
                binding: Some("terminal:prompt_next"),
                shortcut: "",
                action: PaletteAction::PromptJumpNext,
            },
            PaletteItem {
                name: "Copy Last Command Output",
                description: "Copy the previous command's output (OSC 133)",
                binding: Some("terminal:copy_last_output"),
                shortcut: "",
                action: PaletteAction::CopyLastOutput,
            },
            PaletteItem {
                name: "Jump to First Failed Block",
                description: "Select and reveal the oldest failed command block (OSC 133)",
                binding: Some("block:jump_first_failed"),
                shortcut: "",
                action: PaletteAction::BlockJumpFirstFailed,
            },
            PaletteItem {
                name: "Jump to Previous Failed Block",
                description: "Select and reveal the nearest older failed command block",
                binding: Some("block:jump_prev_failed"),
                shortcut: "",
                action: PaletteAction::BlockJumpPrevFailed,
            },
            PaletteItem {
                name: "Jump to Next Failed Block",
                description: "Select and reveal the nearest newer failed command block",
                binding: Some("block:jump_next_failed"),
                shortcut: "",
                action: PaletteAction::BlockJumpNextFailed,
            },
            PaletteItem {
                name: "Copy Block Command",
                description: "Copy the selected (or latest) command block's command line",
                binding: Some("block:copy_command"),
                shortcut: "",
                action: PaletteAction::BlockCopyCommand,
            },
            PaletteItem {
                name: "Copy Block Output",
                description: "Copy the selected (or latest) command block's output",
                binding: Some("block:copy_output"),
                shortcut: "",
                action: PaletteAction::BlockCopyOutput,
            },
            PaletteItem {
                name: "Recall Block Command",
                description: "Type the selected (or latest) block's command into the prompt",
                binding: Some("block:recall_command"),
                shortcut: "",
                action: PaletteAction::BlockRecallCommand,
            },
            PaletteItem {
                name: "Select All Blocks",
                description: "Select every retained finished block in the current pane",
                binding: Some("block:select_all"),
                shortcut: "",
                action: PaletteAction::BlockSelectAll,
            },
            PaletteItem {
                name: "Clear Blocks",
                description: "Remove every retained finished block from the current pane",
                binding: Some("block:clear"),
                shortcut: "",
                action: PaletteAction::BlockClear,
            },
            PaletteItem {
                name: "Undo Clear Blocks",
                description: "Restore the blocks removed by the most recent Clear Blocks",
                binding: Some("block:undo_clear"),
                shortcut: "",
                action: PaletteAction::BlockUndoClear,
            },
            PaletteItem {
                name: "Select Previous Block",
                description: "Select the previous (older) command block and reveal it",
                binding: Some("block:select_prev"),
                shortcut: "",
                action: PaletteAction::BlockSelectPrev,
            },
            PaletteItem {
                name: "Select Next Block",
                description: "Select the next (newer) command block and reveal it",
                binding: Some("block:select_next"),
                shortcut: "",
                action: PaletteAction::BlockSelectNext,
            },
            PaletteItem {
                name: "Reinput Selected Commands",
                description: "Type selected block commands into the prompt without running them",
                binding: Some("block:reinput_selected_commands"),
                shortcut: "",
                action: PaletteAction::BlockReinputSelectedCommands,
            },
            PaletteItem {
                name: "Copy Block",
                description: "Copy the selected (or latest) block's command and output",
                binding: Some("block:copy_block"),
                shortcut: "",
                action: PaletteAction::BlockCopyBlock,
            },
            PaletteItem {
                name: "Copy Blocks as Markdown",
                description: "Copy selected blocks (or latest block) as Markdown snippets",
                binding: Some("block:copy_markdown"),
                shortcut: "",
                action: PaletteAction::BlockCopyMarkdown,
            },
            PaletteItem {
                name: "Export Session Blocks as Markdown",
                description: "Write retained finalized blocks to a private Markdown file",
                binding: Some("block:export_session_markdown"),
                shortcut: "",
                action: PaletteAction::BlockExportSessionMarkdown,
            },
            PaletteItem {
                name: "Export Session Blocks as JSON",
                description: "Write retained finalized blocks to a private JSON file",
                binding: Some("block:export_session_json"),
                shortcut: "",
                action: PaletteAction::BlockExportSessionJson,
            },
            PaletteItem {
                name: "Compare Selected Block Output",
                description: "Compare two completed blocks in terminal order without running commands",
                binding: Some("block:compare_selected"),
                shortcut: "",
                action: PaletteAction::BlockCompareSelected,
            },
            PaletteItem {
                name: "Compare Output with Previous Run",
                description: "Compare the selected or latest command with its previous run in the same recorded directory",
                binding: Some("block:compare_previous"),
                shortcut: "",
                action: PaletteAction::BlockComparePrevious,
            },
            PaletteItem {
                name: "Export Selected Blocks as Markdown",
                description: "Write only the selected retained blocks to a private Markdown file",
                binding: Some("block:export_selected_markdown"),
                shortcut: "",
                action: PaletteAction::BlockExportSelectedMarkdown,
            },
            PaletteItem {
                name: "Export Selected Blocks as JSON",
                description: "Write only the selected retained blocks with their capture metadata",
                binding: Some("block:export_selected_json"),
                shortcut: "",
                action: PaletteAction::BlockExportSelectedJson,
            },
            PaletteItem {
                name: "Collapse or Expand Block Output",
                description: "Fold the selected block's output into a summary row, or unfold it",
                binding: Some("block:toggle_collapse"),
                shortcut: "",
                action: PaletteAction::BlockToggleCollapse,
            },
            PaletteItem {
                name: "Search Blocks",
                description: "Search every command block's command and output",
                binding: Some("block:search"),
                shortcut: "",
                action: PaletteAction::BlockSearch,
            },
            PaletteItem {
                name: "Toggle Block Bookmark",
                description: "Bookmark or unbookmark the selected (or latest) block",
                binding: Some("block:toggle_bookmark"),
                shortcut: "",
                action: PaletteAction::BlockToggleBookmark,
            },
            PaletteItem {
                name: "Jump to Previous Block Bookmark",
                description: "Select and reveal the nearest older bookmarked block",
                binding: Some("block:jump_prev_bookmark"),
                shortcut: "",
                action: PaletteAction::BlockJumpPrevBookmark,
            },
            PaletteItem {
                name: "Jump to Next Block Bookmark",
                description: "Select and reveal the nearest newer bookmarked block",
                binding: Some("block:jump_next_bookmark"),
                shortcut: "",
                action: PaletteAction::BlockJumpNextBookmark,
            },
            PaletteItem {
                name: "Fix Failed Block with Agent",
                description: "Start a fresh Agent task to fix the selected (or latest) failed block",
                binding: Some("block:fix_with_agent"),
                shortcut: "",
                action: PaletteAction::BlockFixWithAgent,
            },
            PaletteItem {
                name: "Explain Failed Block with Agent",
                description: "Start a fresh Agent task to explain the selected (or latest) failed block",
                binding: Some("block:explain_with_agent"),
                shortcut: "",
                action: PaletteAction::BlockExplainWithAgent,
            },
            PaletteItem {
                name: "Retry Failed Block",
                description: "Replay the selected (or latest) failed block's exact command when its cwd still matches",
                binding: Some("block:retry_failed"),
                shortcut: "",
                action: PaletteAction::BlockRetryFailed,
            },
            PaletteItem {
                name: "Command History",
                description: "Fuzzy-search persisted commands and type one into the prompt",
                binding: None,
                shortcut: "Ctrl+Shift+H",
                action: PaletteAction::CommandHistory,
            },
            PaletteItem {
                name: "Workflows",
                description: "Pick a parameterized workflow, fill its arguments, and type the rendered command into the prompt",
                binding: None,
                shortcut: "Ctrl+Shift+M",
                action: PaletteAction::OpenWorkflows,
            },
            PaletteItem {
                name: "Clear Screen",
                description: "Clear the terminal screen",
                binding: Some("terminal:clear"),
                shortcut: "",
                action: PaletteAction::ClearScreen,
            },
            PaletteItem {
                name: "Remote Desktop",
                description: "Open a JWM remote desktop viewer",
                binding: Some("remote:desktop"),
                shortcut: "",
                action: PaletteAction::RemoteDesktop,
            },
            PaletteItem {
                name: "Install or update jsh",
                description: "Install jterm's companion shell, or update the installed one",
                binding: None,
                shortcut: "",
                action: PaletteAction::InstallJsh,
            },
            PaletteItem {
                name: "Open Codex CLI in new tab",
                description: "Start in the active local terminal directory without sending a prompt",
                binding: Some("agent:launch:codex"),
                shortcut: "",
                action: PaletteAction::LaunchCodex,
            },
            PaletteItem {
                name: "Open agy CLI in new tab",
                description: "Start in the active local terminal directory without sending a prompt",
                binding: Some("agent:launch:agy"),
                shortcut: "",
                action: PaletteAction::LaunchAgy,
            },
            PaletteItem {
                name: "Resume Codex CLI in new tab",
                description: "Continue the latest conversation with codex resume --last",
                binding: Some("agent:resume:codex"),
                shortcut: "",
                action: PaletteAction::ResumeCodex,
            },
            PaletteItem {
                name: "Resume agy CLI in new tab",
                description: "Continue the latest Antigravity conversation with agy --continue",
                binding: Some("agent:resume:agy"),
                shortcut: "",
                action: PaletteAction::ResumeAgy,
            },
            PaletteItem {
                name: "Open Claude in new tab",
                description: "Launch Claude Code at the active pane working directory",
                binding: Some("agent:launch:claude"),
                shortcut: "",
                action: PaletteAction::LaunchClaude,
            },
            PaletteItem {
                name: "Open OpenCode in new tab",
                description: "Launch OpenCode at the active pane working directory",
                binding: Some("agent:launch:opencode"),
                shortcut: "",
                action: PaletteAction::LaunchOpenCode,
            },
            PaletteItem {
                name: "Open Kimi in new tab",
                description: "Launch Kimi Code at the active pane working directory",
                binding: Some("agent:launch:kimi"),
                shortcut: "",
                action: PaletteAction::LaunchKimi,
            },
            PaletteItem {
                name: "Greet companion",
                description: "Say hello to the idle live companion (Full or Calm)",
                binding: Some("organism:hello"),
                shortcut: "",
                action: PaletteAction::GreetCompanion,
            },
            PaletteItem {
                name: jterm_core::keybindings::EvaAction::Ask.title(),
                description: jterm_core::keybindings::EvaAction::Ask.description(),
                binding: None,
                shortcut: "",
                action: PaletteAction::EvaAsk,
            },
            PaletteItem {
                name: jterm_core::keybindings::EvaAction::ExplainSelection.title(),
                description: jterm_core::keybindings::EvaAction::ExplainSelection.description(),
                binding: None,
                shortcut: "",
                action: PaletteAction::EvaExplainSelection,
            },
            PaletteItem {
                name: jterm_core::keybindings::EvaAction::NeedsYou.title(),
                description: jterm_core::keybindings::EvaAction::NeedsYou.description(),
                binding: None,
                shortcut: "",
                action: PaletteAction::EvaNeedsYou,
            },
            PaletteItem {
                name: jterm_core::keybindings::EvaAction::PauseCloud.title(),
                description: jterm_core::keybindings::EvaAction::PauseCloud.description(),
                binding: None,
                shortcut: "",
                action: PaletteAction::EvaPauseCloud,
            },
        ];
        for theme in crate::welcome_scene::WelcomeTheme::ALL {
            all.push(PaletteItem {
                name: theme.command_label(),
                description: "Choose this scene and show the workspace wallpaper; retain the animation preference",
                binding: Some(theme.command_id()),
                shortcut: "",
                action: PaletteAction::WallpaperSet(theme),
            });
        }
        let row_identities = all.iter().map(|_| std::sync::Arc::new(())).collect();
        let search = all
            .iter()
            .map(|item| CommandSearch::new(item, bindings))
            .collect();
        let filtered_indices = (0..all.len()).collect();
        Self {
            epoch: std::sync::Arc::new(()),
            quick_epoch: std::sync::Arc::new(()),
            viewport: Default::default(),
            quick_revision: std::sync::Arc::new(()),
            input_rejected: false,
            opening_paste: None,
            greeting_target: None,
            quick_select: None,
            is_open: false,
            query: String::new(),
            shortcut_filter: ShortcutFilters::default(),
            command_error: None,
            selected: 0,
            all,
            row_identities,
            matcher: SkimMatcherV2::default(),
            search,
            filtered_indices,
            #[cfg(test)]
            rebuild_count: 0,
            mru: Vec::new(),
        }
    }

    /// Record an action as just-used so it sorts to the top of the empty-query
    /// list next time the palette is opened. Caps at 16 entries; duplicate
    /// inserts are deduplicated to the front.
    pub fn record_use(&mut self, action: PaletteAction) {
        // Keep CLI actions in the list without making an empty palette's
        // default Enter action start a new process.
        if action.opens_cli_tab() || action == PaletteAction::CopyDirectory {
            return;
        }
        if self.mru.first() == Some(&action) {
            return;
        }
        self.mru.retain(|a| *a != action);
        self.mru.insert(0, action);
        const MRU_CAP: usize = 16;
        if self.mru.len() > MRU_CAP {
            self.mru.truncate(MRU_CAP);
        }
        if self.query.is_empty() {
            self.rebuild_filtered();
        }
    }

    pub fn open(&mut self) {
        if self.quick_select.is_some() {
            self.close();
        }
        self.epoch = std::sync::Arc::new(());
        self.greeting_target = None;
        self.is_open = true;
        self.set_query("");
    }

    pub fn close(&mut self) {
        self.opening_paste = None;
        self.greeting_target = None;
        self.is_open = false;
        if self.quick_select.take().is_some() {
            self.input_rejected = false;
            self.query.clear();
            self.selected = 0;
            self.rebuild_filtered();
        }
    }

    /// Rows keep their original identity through filter edits, but even a
    /// reused row number belongs to a different snapshot after a refresh.
    pub(crate) fn set_quick_select(&mut self, mut picker: crate::quick_select::QuickSelect) {
        // F5 keeps the editor, but a clipboard read started over the old
        // snapshot must never edit the replacement's query.
        self.opening_paste = None;
        self.quick_epoch = std::sync::Arc::new(());
        picker.clear_marks();
        // Row ids belong to the complete snapshot, including filtered rows.
        self.row_identities
            .resize_with(self.all.len().max(picker.snapshot_len()), || {
                std::sync::Arc::new(())
            });
        self.quick_select = Some(picker);
        self.filtered_indices.clear();
        self.selected = 0;
        self.rebuild_filtered();
    }

    pub(crate) fn quick_epoch(&self) -> std::sync::Arc<()> {
        self.quick_epoch.clone()
    }

    pub(crate) fn quick_revision(&self) -> std::sync::Arc<()> {
        self.quick_revision.clone()
    }

    pub(crate) fn accepts_quick_epoch(&self, epoch: &std::sync::Arc<()>) -> bool {
        self.is_open
            && self.quick_select.is_some()
            && std::sync::Arc::ptr_eq(&self.quick_epoch, epoch)
    }

    pub(crate) fn result_count(&self) -> usize {
        self.quick_select
            .as_ref()
            .map_or(self.filtered_indices.len(), |picker| picker.len())
    }

    pub(crate) fn copy_at_row(&self, epoch: &std::sync::Arc<()>, id: usize) -> Option<String> {
        if !self.accepts_quick_epoch(epoch) {
            return None;
        }
        self.quick_select.as_ref()?.copy_row(id)
    }

    fn accepts_quick_revision(
        &self,
        epoch: &std::sync::Arc<()>,
        revision: &std::sync::Arc<()>,
        query: &str,
    ) -> bool {
        self.accepts_quick_epoch(epoch)
            && std::sync::Arc::ptr_eq(&self.quick_revision, revision)
            && self.query == query
    }

    /// Apply a key to the live selection without rerunning the filter.
    /// Only a real change retires rendered callbacks.
    pub(crate) fn mark_quick(&mut self, action: MarkAction) -> bool {
        let Some(picker) = &mut self.quick_select else {
            return false;
        };
        // A pointer can uncheck a row above the keyboard highlight. Preserve
        // that highlighted item's identity as the earlier row disappears.
        let removed_above = picker.reviewing()
            && match action {
                MarkAction::ToggleRow(id) => picker
                    .results()
                    .nth(self.selected)
                    .is_some_and(|(selected_id, _)| id < selected_id),
                MarkAction::ToggleAt(position) => position < self.selected,
                _ => false,
            };
        let changed = self.is_open
            && self.opening_paste.is_none()
            && match action {
                MarkAction::ToggleAt(position) => picker.toggle_at(position),
                MarkAction::ToggleRow(id) => picker.toggle_row(id),
                MarkAction::ToggleVisible => picker.toggle_visible(),
                MarkAction::ToggleReview => picker.toggle_review(&mut self.selected),
                MarkAction::Clear => picker.clear_marks(),
            };
        if changed {
            self.viewport.get_mut().reset(0.);
            if picker.reviewing() && !matches!(action, MarkAction::ToggleReview) {
                // Removing the highlight picks the next or last mark.
                self.selected = self
                    .selected
                    .saturating_sub(usize::from(removed_above))
                    .min(picker.len().saturating_sub(1));
            }
            self.quick_revision = std::sync::Arc::new(());
        }
        changed
    }

    pub(crate) fn mark_matches(
        &mut self,
        epoch: &std::sync::Arc<()>,
        revision: &std::sync::Arc<()>,
        query: &str,
        action: MarkAction,
    ) -> bool {
        self.accepts_quick_revision(epoch, revision, query) && self.mark_quick(action)
    }

    pub(crate) fn copy_matches(
        &self,
        epoch: &std::sync::Arc<()>,
        revision: &std::sync::Arc<()>,
        query: &str,
        format: MatchFormat,
    ) -> Option<String> {
        if !self.accepts_quick_revision(epoch, revision, query) {
            return None;
        }
        format.copy(self.quick_select.as_ref()?)
    }

    pub fn bind_greeting_target(&mut self, target: Option<usize>) {
        if self.is_open {
            self.greeting_target = target;
        }
    }

    pub fn greeting_target(&self) -> Option<usize> {
        self.is_open.then_some(self.greeting_target).flatten()
    }

    pub fn toggle(&mut self) {
        if self.is_open {
            self.close();
        } else {
            self.open();
        }
    }

    /// Borrow the already ranked rows so a repaint never copies the list.
    pub(crate) fn filtered_rows(&self) -> impl ExactSizeIterator<Item = (&usize, &PaletteItem)> {
        self.filtered_indices
            .iter()
            .map(|index| (index, &self.all[*index]))
    }

    #[cfg(test)]
    pub fn filtered(&self) -> Vec<(usize, &PaletteItem)> {
        self.filtered_rows().map(|(&i, item)| (i, item)).collect()
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// Refresh the same shortcut index used for both matching and labels.
    /// Loading a config while navigating a different picker leaves it intact.
    pub(crate) fn update_bindings(&mut self, bindings: &KeyBindings) {
        for (entry, item) in self.search.iter_mut().zip(&self.all) {
            entry.shortcuts = item.shortcuts(bindings);
        }
        if self.filtering_shortcuts() {
            let previous = self.filtered_indices.get(self.selected).copied();
            self.rebuild_filtered();
            self.selected = previous
                .and_then(|id| self.filtered_indices.iter().position(|&i| i == id))
                .unwrap_or(0);
        }
    }

    pub(crate) fn filtering_shortcuts(&self) -> bool {
        self.quick_select.is_none() && self.shortcut_filter.active()
    }

    pub(crate) fn shortcut_label(&self, index: usize) -> Option<String> {
        self.shortcut_filter
            .label(&self.search.get(index)?.shortcuts)
    }

    pub(crate) fn empty_command_hint(&self) -> &'static str {
        self.command_error.unwrap_or(if self.filtering_shortcuts() {
            "No commands match this shortcut filter"
        } else {
            "No commands match"
        })
    }

    /// A known keybindings.toml namespace selects command IDs directly.
    /// The first token is a prefix. Additional words narrow the command
    /// within that namespace, so "block: json export" works in either order.
    /// A typo must never fall through to an unrelated fuzzy action.
    fn filter_binding_ids(items: &[PaletteItem], query: &str, indices: &mut Vec<usize>) -> bool {
        let Some((namespace, rest)) = binding_query(query) else {
            return false;
        };
        let mut normalized = rest.replace('：', ":");
        normalized.make_ascii_lowercase();
        let (prefix, terms) = normalized.split_once(' ').unwrap_or((&normalized, ""));
        let mut known = false;
        indices.clear();
        for (index, item) in items.iter().enumerate() {
            let Some((name, command)) = item.binding.and_then(|id| id.split_once(':')) else {
                continue;
            };
            if !name.eq_ignore_ascii_case(namespace) {
                continue;
            }
            known = true;
            if command.starts_with(prefix)
                && terms
                    .split_ascii_whitespace()
                    .all(|word| command.contains(word))
            {
                if command == normalized {
                    indices.insert(0, index);
                } else {
                    indices.push(index);
                }
            }
        }
        known
    }

    /// Matching belongs to query/MRU changes, never repaint, navigation or
    /// activation. Names/descriptions are immutable and prepared only once.
    fn rebuild_filtered(&mut self) {
        self.viewport.get_mut().reset(0.);
        #[cfg(test)]
        {
            self.rebuild_count += 1;
        }
        self.shortcut_filter = ShortcutFilters::default();
        self.command_error = None;
        if let Some(picker) = &mut self.quick_select {
            self.quick_revision = std::sync::Arc::new(());
            if self.opening_paste.is_some() {
                picker.wait_for_paste();
            } else if self.input_rejected {
                picker.reject_input();
            } else {
                picker.filter(&self.query);
            }
            return;
        }
        if self.input_rejected {
            self.reject_command_input();
            return;
        }
        let terms = match shortcut_query(&self.query) {
            Err(hint) => {
                self.filtered_indices.clear();
                self.command_error = Some(hint);
                return;
            }
            Ok(Some((filter, terms))) => {
                self.shortcut_filter = filter;
                Some(terms)
            }
            Ok(None) => None,
        };
        self.filter_commands(terms.as_deref());
        if self.shortcut_filter.active() {
            self.filtered_indices
                .retain(|&i| self.shortcut_filter.matches_row(&self.search[i].shortcuts));
        }
    }

    fn filter_commands(&mut self, terms: Option<&str>) {
        let text = terms.unwrap_or(&self.query);
        if let Some(needle) = crate::welcome_scene::WelcomeTheme::palette_query(text) {
            self.filtered_indices.clear();
            self.filtered_indices
                .extend(
                    self.all
                        .iter()
                        .enumerate()
                        .filter_map(|(i, item)| match item.action {
                            PaletteAction::WallpaperSet(theme) if theme.matches_query(needle) => {
                                Some(i)
                            }
                            _ => None,
                        }),
                );
            return;
        }
        if text.is_empty() {
            // MRU first (preserving recency order), then everything else in
            // declaration order so the list is stable and complete.
            let mut out = Vec::with_capacity(self.all.len());
            let mut seen = vec![false; self.all.len()];
            for a in &self.mru {
                if let Some((i, _)) = self.all.iter().enumerate().find(|(_, it)| it.action == *a) {
                    if !seen[i] {
                        seen[i] = true;
                        out.push(i);
                    }
                }
            }
            for (i, &present) in seen.iter().enumerate() {
                if !present {
                    out.push(i);
                }
            }
            self.filtered_indices = out;
            return;
        }
        if Self::filter_binding_ids(&self.all, text, &mut self.filtered_indices) {
            return;
        }
        self.filtered_indices.clear();
        let raw = command_text(text);
        let query = raw.to_ascii_lowercase();
        if query.is_empty() {
            return;
        }
        let preferred = chinese_terminal_action(text).or_else(|| preferred_cli_action(&query));
        let words: Vec<_> = query.split_ascii_whitespace().collect();
        let smart_case = words.len() == 1 && raw != query;
        // Keep prefix collisions together. "CB" includes Copy Block Command
        // as well as Clear Blocks. A mixed-case fragment retains Skim's case.
        let initials = (words.len() == 1
            && query.len() > 1
            && (!smart_case || raw.bytes().all(|b| b.is_ascii_uppercase()))
            && self.search.iter().any(|entry| entry.initials == query))
        .then(|| query.to_ascii_uppercase());
        let mut best = None;
        for (i, (entry, item)) in self.search.iter_mut().zip(&self.all).enumerate() {
            entry.rank = if preferred == Some(item.action) {
                Some(CommandRank::Preferred)
            } else if let Some(caps) = &initials {
                entry.initials.starts_with(&query).then(|| {
                    CommandRank::Initials(
                        self.matcher
                            .fuzzy_match(&entry.text, caps)
                            .unwrap_or_default(),
                    )
                })
            } else {
                entry.literal_rank(item.name.len(), &query, &words, smart_case)
            };
            if entry.rank.is_some() {
                best = best.max(entry.rank);
                self.filtered_indices.push(i);
            }
        }
        // Exact initials are useful only if incidental substrings do not
        // flood the list. Keep fuzzy alternatives for less specific short
        // queries, and fall back to fuzzy phrases if no words matched.
        if best.is_none() || (words.len() == 1 && best < Some(CommandRank::NameWord)) {
            for (i, entry) in self.search.iter_mut().enumerate() {
                if entry.rank.is_some() || query.len() > entry.text.len() {
                    continue;
                }
                if let Some(score) = self.matcher.fuzzy_match(&entry.text, raw) {
                    entry.rank = Some(CommandRank::Fuzzy(score));
                    self.filtered_indices.push(i);
                }
            }
        }
        // Reuse the result buffer and retain declaration order for ties.
        self.filtered_indices
            .sort_unstable_by_key(|&i| (std::cmp::Reverse(self.search[i].rank), i));
    }

    /// 高亮项下移（在过滤结果中循环）。
    pub fn select_next(&mut self) {
        let len = self.result_count();
        if len == 0 {
            self.selected = 0;
        } else {
            self.selected = (self.selected + 1) % len;
        }
    }

    /// 高亮项上移（在过滤结果中循环）。
    pub fn select_prev(&mut self) {
        let len = self.result_count();
        if len == 0 {
            self.selected = 0;
        } else {
            self.selected = if self.selected == 0 {
                len - 1
            } else {
                self.selected - 1
            };
        }
    }

    /// 当前高亮项的动作（按过滤结果中的位置）。
    pub fn selected_action(&self) -> Option<PaletteAction> {
        if self.awaiting_opening_paste() {
            return None;
        }
        self.filtered_indices
            .get(self.selected)
            .map(|&index| self.all[index].action)
    }

    // The opener and Ctrl+V can arrive in the same native batch, before
    // the input widget exists. Only an untouched, empty palette can accept
    // this fallback. Real edits and reopening retire the one-shot token.
    pub(crate) fn begin_opening_paste(&mut self) -> Option<std::sync::Arc<()>> {
        if !self.is_open
            || !self.query.is_empty()
            || self.selected != 0
            || self.opening_paste.is_some()
            // Review already owns a live editor. Cancelling a late opener
            // paste must not turn an empty review into an export of all rows.
            || self.quick_select.as_ref().is_some_and(|p| p.reviewing())
        {
            return None;
        }
        let token = std::sync::Arc::new(());
        self.opening_paste = Some(token.clone());
        if self.quick_select.is_some() {
            self.rebuild_filtered();
        }
        Some(token)
    }

    pub(crate) fn cancel_opening_paste(&mut self) {
        if self.opening_paste.take().is_some() && self.quick_select.is_some() {
            self.rebuild_filtered();
        }
    }

    pub(crate) fn awaiting_opening_paste(&self) -> bool {
        self.opening_paste.is_some()
    }

    pub(crate) fn finish_opening_paste(
        &mut self,
        token: &std::sync::Arc<()>,
        text: Option<String>,
    ) -> bool {
        if !self
            .opening_paste
            .as_ref()
            .is_some_and(|current| std::sync::Arc::ptr_eq(current, token))
        {
            return false;
        }
        if !self.is_open || !self.query.is_empty() || self.selected != 0 {
            self.cancel_opening_paste();
            return false;
        }
        let Some(mut text) = text else {
            self.cancel_opening_paste();
            return false;
        };
        // Preserve the ordinary command paste ending in a line break.
        // Never join parts of a shortcut that were on separate lines.
        if self.quick_select.is_none() {
            if !has_shortcut_field(&text) {
                text.truncate(text.trim_end_matches(['\r', '\n']).len());
            }
            if text.contains(char::is_control) {
                self.opening_paste = None;
                self.reject_command_input();
                return false;
            }
        }
        self.set_query(text)
    }

    /// Identity of this opening, retained by rendered input/row callbacks.
    pub fn epoch(&self) -> std::sync::Arc<()> {
        std::sync::Arc::clone(&self.epoch)
    }

    pub fn row_identity(&self, index: usize) -> Option<std::sync::Arc<()>> {
        self.row_identities.get(index).cloned()
    }

    pub fn accepts_epoch(&self, epoch: &std::sync::Arc<()>) -> bool {
        self.is_open && std::sync::Arc::ptr_eq(&self.epoch, epoch)
    }

    /// A row may act only while its opening and filtered entry are current.
    /// A duplicate event after close must not act on a newly active tab.
    pub fn action_at(&self, epoch: &std::sync::Arc<()>, index: usize) -> Option<PaletteAction> {
        if self.awaiting_opening_paste() || !self.accepts_epoch(epoch) {
            return None;
        }
        self.filtered_indices
            .contains(&index)
            .then(|| self.all[index].action)
    }

    fn reject_command_input(&mut self) {
        self.viewport.get_mut().reset(0.);
        self.input_rejected = true;
        self.filtered_indices.clear();
        self.selected = 0;
        self.shortcut_filter = ShortcutFilters::default();
        self.command_error =
            Some("Input rejected. Edit the query or paste a shorter, single line.");
    }

    /// Replace the query and highlight the first row. A clipped or altered
    /// Quick Select filter could silently drop an exclusion before bulk copy.
    /// Return whether an edit was applied, including recovery after rejection.
    pub fn set_query(&mut self, query: impl Into<String>) -> bool {
        // Apply an edit in one rebuild. Even an unchanged editor value
        // cancels the request and must restore the suspended results.
        let suspended = self.opening_paste.take().is_some() && self.quick_select.is_some();
        let mut raw = query.into();
        let query = if self.quick_select.is_some() {
            if raw.len() <= MAX_PALETTE_QUERY_BYTES {
                crate::quick_select::normalize_filter_spaces(&mut raw);
            }
            if raw.len() > MAX_PALETTE_QUERY_BYTES || crate::review_text::line_is_unsafe(&raw) {
                self.input_rejected = true;
                self.selected = 0;
                self.rebuild_filtered();
                return false;
            }
            raw
        } else {
            let query = terminal_query(&raw, &self.all);
            if contains_spoofing_or_replacement(&query)
                || ((raw.len() > MAX_PALETTE_QUERY_BYTES || raw.contains(char::is_control))
                    && (has_shortcut_field(&query)
                        || has_shortcut_field(&raw)
                        || crate::welcome_scene::WelcomeTheme::palette_query(&query).is_some()
                        || crate::welcome_scene::WelcomeTheme::palette_query(&raw).is_some()
                        || crate::welcome_scene::WelcomeTheme::visibility_query(&query).is_some()
                        || crate::welcome_scene::WelcomeTheme::visibility_query(&raw).is_some()))
            {
                self.reject_command_input();
                return false;
            }
            query
        };
        self.selected = 0;
        if !self.input_rejected && self.query == query {
            if suspended {
                self.rebuild_filtered();
            }
            return false;
        }
        self.input_rejected = false;
        self.query = query;
        self.rebuild_filtered();
        true
    }

    /// Append typed text. Returns whether the stored query changed.
    pub fn push_query_text(&mut self, text: &str) -> bool {
        let mut query = self.query.clone();
        query.push_str(text);
        self.set_query(query)
    }

    /// Delete the last character of the query. Returns whether anything was
    /// deleted.
    pub fn backspace(&mut self) -> bool {
        self.cancel_opening_paste();
        if self.query.pop().is_none() && !self.input_rejected {
            return false;
        }
        self.input_rejected = false;
        self.selected = 0;
        self.rebuild_filtered();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallpaper_visibility_queries_have_explicit_show_and_hide_actions() {
        let mut p = PaletteState::new();
        p.open();
        for (query, expected) in [
            ("显示壁纸", PaletteAction::WallpaperShow),
            ("Show wallpaper", PaletteAction::WallpaperShow),
            ("wallpaper:show", PaletteAction::WallpaperShow),
            ("隐藏壁纸", PaletteAction::WallpaperHide),
            ("Hide wallpaper", PaletteAction::WallpaperHide),
            ("wallpaper:hide", PaletteAction::WallpaperHide),
        ] {
            p.set_query(query);
            assert_eq!(p.selected_action(), Some(expected), "{query}");
        }
    }

    #[test]
    fn wallpaper_scene_queries_are_a_separate_exact_catalog_scope() {
        use crate::welcome_scene::WelcomeTheme;
        let mut p = PaletteState::new();
        p.open();
        for prefix in ["wallpaper:", "壁纸："] {
            p.set_query(prefix);
            assert_eq!(p.result_count(), 12);
            assert!(p
                .filtered_rows()
                .all(|(_, item)| matches!(item.action, PaletteAction::WallpaperSet(_))));
        }
        for theme in WelcomeTheme::ALL {
            for query in [
                theme.command_id().to_owned(),
                format!("壁纸：{}", theme.chinese_name()),
                theme.as_str().to_owned(),
                theme.chinese_name().to_owned(),
            ] {
                p.set_query(&query);
                assert_eq!(p.result_count(), 1, "{query}");
                assert_eq!(
                    p.selected_action(),
                    Some(PaletteAction::WallpaperSet(theme)),
                    "{query}"
                );
                assert!(PaletteAction::WallpaperSet(theme).accepts_source(Some(3), Some(4)));
            }
        }
        for invalid in [
            "wallpaper:unknown",
            "壁纸：不存在",
            "wallpaper:aurora extra",
        ] {
            p.set_query(invalid);
            assert_eq!(p.selected_action(), None, "{invalid}");
        }
        for oversized in [
            format!(
                "wallpaper:aurora{}suffix",
                " ".repeat(MAX_PALETTE_QUERY_BYTES)
            ),
            format!("Aurora{}", " ".repeat(MAX_PALETTE_QUERY_BYTES)),
        ] {
            p.set_query(oversized);
            assert_eq!(p.selected_action(), None);
        }
        for (query, action) in [
            ("wallpaper:toggle", PaletteAction::WallpaperToggle),
            ("wallpaper:motion", PaletteAction::WallpaperMotion),
            ("wallpaper:next", PaletteAction::WallpaperNext),
            ("wallpaper:previous", PaletteAction::WallpaperPrevious),
            ("Show wallpaper", PaletteAction::WallpaperShow),
            ("显示壁纸", PaletteAction::WallpaperShow),
            ("Hide wallpaper", PaletteAction::WallpaperHide),
            ("隐藏壁纸", PaletteAction::WallpaperHide),
        ] {
            p.set_query(query);
            assert_eq!(p.selected_action(), Some(action), "{query}");
        }
        let mut picker = crate::quick_select::QuickSelect::new();
        picker.scan("./wallpaper:aurora.rs");
        p.set_quick_select(picker);
        p.set_query("wallpaper:aurora");
        assert_eq!(
            p.quick_select.as_ref().unwrap().copy_all().as_deref(),
            Some("./wallpaper:aurora.rs")
        );
    }

    #[test]
    fn workspace_productivity_search_preserves_pane_copy_ownership() {
        use PaletteAction::*;
        let mut palette = PaletteState::new();
        palette.open();
        for (query, action) in [
            ("Copy current directory", CopyDirectory),
            ("复制当前目录", CopyDirectory),
            ("切换壁纸", WallpaperToggle),
            ("Toggle workspace wallpaper", WallpaperToggle),
            ("Toggle wallpaper animation", WallpaperMotion),
            ("切换壁纸动画", WallpaperMotion),
            ("壁纸动画", WallpaperMotion),
            ("wallpaper:motion", WallpaperMotion),
            ("下一张壁纸", WallpaperNext),
            ("wallpaper:next", WallpaperNext),
            ("上一张壁纸", WallpaperPrevious),
            ("Previous wallpaper", WallpaperPrevious),
        ] {
            palette.set_query(query);
            assert_eq!(palette.selected_action(), Some(action), "{query}");
        }
        assert!(!CopyDirectory.accepts_source(Some(7), Some(8)));
        assert!(!CopyDirectory.accepts_source(Some(7), None));
        for action in [
            WallpaperToggle,
            WallpaperMotion,
            WallpaperNext,
            WallpaperPrevious,
        ] {
            assert!(action.accepts_source(Some(7), Some(8)));
        }
        palette.record_use(CopyDirectory);
        assert!(!palette.mru.contains(&CopyDirectory));
    }

    const MATCH_FORMATS: [MatchFormat; 7] = [
        MatchFormat::Lines,
        MatchFormat::Json,
        MatchFormat::Paths,
        MatchFormat::FileNames,
        MatchFormat::Directories,
        MatchFormat::Args,
        MatchFormat::Locations,
    ];

    #[test]
    fn palette_actions_never_retarget_a_neighbor_after_source_exit() {
        use PaletteAction::*;
        let mut palette = PaletteState::new();
        palette.open();
        for (query, action) in [
            ("json export", BlockExportSessionJson),
            (
                "Export Session Blocks as Markdown",
                BlockExportSessionMarkdown,
            ),
            ("复制命令块输出", BlockCopyOutput),
            ("Paste", Paste),
            ("Close Focused Pane", ClosePane),
        ] {
            palette.set_query(query);
            assert_eq!(palette.selected_action(), Some(action), "{query}");
            assert!(action.accepts_source(Some(7), Some(7)));
            assert!(!action.accepts_source(Some(7), Some(8)));
            assert!(!action.accepts_source(Some(7), None));
            assert!(!action.accepts_source(None, None));
        }
        assert!(QuickPaneSwitch.accepts_source(Some(7), Some(8)));
        assert!(OpenSettings.accepts_source(None, None));
    }

    #[test]
    fn cli_tabs_never_become_the_default_on_reopen() {
        let mut palette = PaletteState::new();
        palette.open();
        palette.record_use(PaletteAction::Copy);
        for action in [
            PaletteAction::LaunchCodex,
            PaletteAction::LaunchAgy,
            PaletteAction::ResumeCodex,
            PaletteAction::ResumeAgy,
            PaletteAction::LaunchClaude,
            PaletteAction::LaunchOpenCode,
            PaletteAction::LaunchKimi,
        ] {
            assert!(action.accepts_source(Some(7), Some(7)));
            assert!(!action.accepts_source(Some(7), Some(8)));
            assert!(!action.accepts_source(None, Some(7)));
            assert!(!action.accepts_source(None, None));
            assert!(!action.accepts_source(Some(7), None));
            palette.set_query("cli");
            palette.record_use(action);
            palette.close();
            palette.open();
            assert_eq!(palette.selected_action(), Some(PaletteAction::Copy));
            assert_eq!(palette.mru, [PaletteAction::Copy]);
            assert_eq!(
                palette
                    .filtered()
                    .iter()
                    .filter(|(_, item)| item.action == action)
                    .count(),
                1
            );
        }
    }

    #[test]
    fn words_in_any_order_find_titles_and_descriptions_without_extra_fuzzy_rows() {
        let mut palette = PaletteState::new();
        palette.open();
        for query in ["> JSON  export  ", "export json", "json export"] {
            palette.set_query(query);
            assert_eq!(
                palette
                    .filtered_rows()
                    .map(|(_, item)| item.action)
                    .collect::<Vec<_>>(),
                [
                    PaletteAction::BlockExportSessionJson,
                    PaletteAction::BlockExportSelectedJson,
                ],
                "{query}"
            );
        }
        palette.set_query("nt");
        assert_eq!(palette.result_count(), 2);
        assert_eq!(palette.selected_action(), Some(PaletteAction::NewTab));
        palette.select_next();
        assert_eq!(palette.selected_action(), Some(PaletteAction::NextTab));
        for (query, expected) in [
            (
                "selected JSON export",
                PaletteAction::BlockExportSelectedJson,
            ),
            ("export metadata", PaletteAction::BlockExportSelectedJson),
            ("pane right focus", PaletteAction::FocusPaneRight),
            ("divider right", PaletteAction::ResizePaneRight),
            ("hashes select", PaletteAction::QuickSelect),
            ("tab new", PaletteAction::NewTab),
            (
                "SHELL TAB NEW",
                PaletteAction::NewTabMode(crate::config::TerminalMode::Shell),
            ),
            ("NT", PaletteAction::NewTab),
            ("fpr", PaletteAction::FocusPaneRight),
            ("Qck Slct", PaletteAction::QuickSelect),
        ] {
            palette.set_query(query);
            assert_eq!(palette.selected_action(), Some(expected), "{query}");
            let (&index, _) = palette.filtered_rows().next().unwrap();
            assert_eq!(palette.action_at(&palette.epoch(), index), Some(expected));
        }
        for query in [
            "  ",
            ">",
            "block:export no_such_format",
            "json export zzzzz",
        ] {
            palette.set_query(query);
            assert_eq!(palette.selected_action(), None, "{query}");
        }
    }

    #[test]
    fn short_queries_keep_smart_case_and_prioritize_whole_title_words() {
        let mut palette = PaletteState::new();
        for (query, action) in [
            (
                "NS",
                PaletteAction::NewTabMode(crate::config::TerminalMode::Shell),
            ),
            ("FR", PaletteAction::OpenSearchReplace),
            ("CB", PaletteAction::BlockCopyCommand),
            ("SP", PaletteAction::SwapPanes),
            ("ST", PaletteAction::QuickTabSwitch),
            ("ide", PaletteAction::ShowCodexIde),
            ("IDE", PaletteAction::ShowCodexIde),
            ("Switch Pane", PaletteAction::QuickPaneSwitch),
        ] {
            palette.set_query(query);
            assert_eq!(palette.selected_action(), Some(action), "{query}");
        }
        palette.set_query("SSH");
        assert_eq!(palette.selected_action(), None);
    }

    #[test]
    fn complete_titles_win_and_filtered_rows_reuse_their_original_identities() {
        let mut palette = PaletteState::new();
        palette.open();
        for index in 0..palette.all.len() {
            let item = palette.all[index];
            palette.set_query(item.name.to_ascii_uppercase());
            assert_eq!(
                palette.selected_action(),
                Some(item.action),
                "{}",
                item.name
            );
            assert_eq!(palette.filtered_rows().next().unwrap().0, &index);
            assert_eq!(palette.filtered_rows().len(), palette.result_count());
        }
        palette.set_query("copy");
        assert_eq!(palette.selected_action(), Some(PaletteAction::Copy));
        palette.set_query("copy block");
        assert_eq!(
            palette.selected_action(),
            Some(PaletteAction::BlockCopyBlock)
        );
    }

    #[test]
    fn opening_paste_cannot_overtake_an_edit_or_another_opening() {
        let mut p = PaletteState::new();
        assert!(p.begin_opening_paste().is_none());
        p.open();
        let old = p.begin_opening_paste().unwrap();
        assert!(p.awaiting_opening_paste());
        assert!(p.begin_opening_paste().is_none());
        p.close();
        p.open();
        let current = p.begin_opening_paste().unwrap();
        assert!(!p.finish_opening_paste(&old, Some("old".into())));
        assert!(p.awaiting_opening_paste());
        assert!(p.finish_opening_paste(&current, Some("新建Codex CLI\r\n".into())));
        assert_eq!(p.query(), "新建Codex CLI");
        assert_eq!(p.selected_action(), Some(PaletteAction::LaunchCodex));
        assert!(!p.finish_opening_paste(&current, Some("duplicate".into())));
        assert!(p.begin_opening_paste().is_none());
        p.set_query("");
        let stale = p.begin_opening_paste().unwrap();
        p.set_query("x");
        p.backspace();
        assert!(!p.finish_opening_paste(&stale, Some("stale".into())));
        let cancelled = p.begin_opening_paste().unwrap();
        p.cancel_opening_paste();
        assert!(!p.finish_opening_paste(&cancelled, Some("blur".into())));
        let missing = p.begin_opening_paste().unwrap();
        assert!(!p.finish_opening_paste(&missing, None));
        assert!(!p.awaiting_opening_paste());
        assert_eq!(p.query(), "");
    }

    #[test]
    fn quick_opening_paste_suspends_rows_marks_and_every_batch_format() {
        let mut p = PaletteState::new();
        p.open();
        let mut picker = crate::quick_select::QuickSelect::new();
        picker.scan("./src/a.rs:7 ./dist/b.rs:8");
        p.set_quick_select(picker);
        let snapshot = p.quick_epoch();
        let before = p.quick_revision();
        let token = p.begin_opening_paste().unwrap();
        assert!(p.begin_opening_paste().is_none());
        assert_eq!(p.result_count(), 0);
        assert_eq!(p.copy_at_row(&snapshot, 0), None);
        let pending = p.quick_revision();
        let picker = p.quick_select.as_ref().unwrap();
        assert_eq!(picker.status(), "Reading clipboard…");
        assert_eq!(picker.results().len(), 0);
        assert_eq!(picker.copy_at(0), None);
        assert!(!picker.has_matches());
        assert!(!picker.has_paths());
        for format in MATCH_FORMATS {
            assert_eq!(format.copy(picker), None);
            assert_eq!(p.copy_matches(&snapshot, &pending, "", format), None);
        }
        assert!(!p.mark_matches(&snapshot, &pending, "", MarkAction::ToggleRow(1)));
        assert!(!p.mark_quick(MarkAction::ToggleAt(0)));
        assert!(!p.mark_quick(MarkAction::ToggleVisible));
        assert!(p.finish_opening_paste(&token, Some("类型：路径　目录：dist".into())));
        assert_eq!(p.query(), "类型：路径 目录：dist");
        assert_eq!(
            p.copy_at_row(&snapshot, 1).as_deref(),
            Some("./dist/b.rs:8")
        );
        assert!(!p.finish_opening_paste(&token, Some("dir:src".into())));
        p.set_query("");
        for revision in [before, pending] {
            assert_eq!(
                p.copy_matches(&snapshot, &revision, "", MatchFormat::Lines),
                None
            );
        }
        assert!(p.mark_quick(MarkAction::ToggleAt(1)));
        let marked = p.begin_opening_paste().unwrap();
        assert!(!p.mark_quick(MarkAction::Clear));
        assert_eq!(p.quick_select.as_ref().unwrap().copy_all(), None);
        assert!(!p.finish_opening_paste(&marked, None));
        assert_eq!(
            p.quick_select.as_ref().unwrap().copy_all().as_deref(),
            Some("./dist/b.rs:8")
        );
    }

    #[test]
    fn quick_opening_paste_rejects_raw_controls_and_truncation() {
        let mut p = PaletteState::new();
        p.open();
        let mut picker = crate::quick_select::QuickSelect::new();
        picker.scan("./engine/a.rs:10");
        p.set_quick_select(picker);
        for raw in [
            "dir:en\ngine",
            "line:1\t0",
            "engine\u{fffd}",
            &"x".repeat(MAX_PALETTE_QUERY_BYTES + 1),
        ] {
            let token = p.begin_opening_paste().unwrap();
            assert!(!p.finish_opening_paste(&token, Some(raw.into())));
            assert!(!p.awaiting_opening_paste());
            let picker = p.quick_select.as_ref().unwrap();
            assert_eq!(picker.filter_error(), Some("Filter rejected"));
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_all(), None);
            assert!(p.set_query(""));
        }
    }

    #[test]
    fn quick_opening_paste_cannot_cross_edits_refresh_blur_or_reopening() {
        let snapshot = || {
            let mut picker = crate::quick_select::QuickSelect::new();
            picker.scan("./a.rs ./b.txt");
            picker
        };
        let mut p = PaletteState::new();
        p.open();
        let ordinary = p.begin_opening_paste().unwrap();
        p.set_quick_select(snapshot());
        let refreshed = p.begin_opening_paste().unwrap();
        p.set_quick_select(snapshot());
        assert_eq!(p.result_count(), 2);
        let edited = p.begin_opening_paste().unwrap();
        p.set_query("x");
        assert!(p.backspace());
        let same = p.begin_opening_paste().unwrap();
        assert!(!p.set_query(""));
        assert_eq!(p.result_count(), 2);
        let blurred = p.begin_opening_paste().unwrap();
        p.cancel_opening_paste();
        assert_eq!(p.result_count(), 2);
        let closed = p.begin_opening_paste().unwrap();
        p.close();
        p.open();
        p.set_quick_select(snapshot());
        let current = p.begin_opening_paste().unwrap();
        for stale in [ordinary, refreshed, edited, same, blurred, closed] {
            assert!(!p.finish_opening_paste(&stale, Some("stale".into())));
            assert!(p.awaiting_opening_paste());
            assert_eq!(p.result_count(), 0);
        }
        assert!(p.finish_opening_paste(&current, Some("ext:txt".into())));
        assert_eq!(
            p.quick_select.unwrap().copy_all().as_deref(),
            Some("./b.txt")
        );
    }

    #[test]
    fn chinese_terminal_phrases_select_existing_actions_by_layout() {
        let mut palette = PaletteState::new();
        assert_eq!(terminal_query("上下　分屏", &palette.all), "上下 分屏");
        for text in [
            "unknown:　focus",
            "打开　Codex",
            "?查询　文本",
            "上下　分屏\u{200b}",
            "新建　标签页 2",
        ] {
            assert_eq!(
                terminal_query(text, &palette.all),
                bound_input_line(text, MAX_PALETTE_QUERY_BYTES)
            );
        }
        for (text, action) in [
            ("快速提取", PaletteAction::QuickSelect),
            ("查找文本", PaletteAction::OpenSearch),
            ("查找并　替换", PaletteAction::OpenSearchReplace),
            ("跨块 搜索", PaletteAction::BlockSearch),
            ("命令历史", PaletteAction::CommandHistory),
            ("复制上次输出", PaletteAction::CopyLastOutput),
            ("复制命令块输出", PaletteAction::BlockCopyOutput),
            ("复制块命令", PaletteAction::BlockCopyCommand),
            ("切换书签", PaletteAction::BlockToggleBookmark),
            ("切换命令块折叠", PaletteAction::BlockToggleCollapse),
            ("首个失败命令块", PaletteAction::BlockJumpFirstFailed),
            ("上一个失败块", PaletteAction::BlockJumpPrevFailed),
            ("下一个失败命令块", PaletteAction::BlockJumpNextFailed),
            ("上一个书签", PaletteAction::BlockJumpPrevBookmark),
            ("下一个书签", PaletteAction::BlockJumpNextBookmark),
            ("对比选中输出", PaletteAction::BlockCompareSelected),
            ("对比上次输出", PaletteAction::BlockComparePrevious),
            ("> 与上次　运行比较", PaletteAction::BlockComparePrevious),
            ("工作流", PaletteAction::OpenWorkflows),
            ("键盘快捷键", PaletteAction::OpenHelp),
            ("切换标签页", PaletteAction::QuickTabSwitch),
            ("切换窗格", PaletteAction::QuickPaneSwitch),
            ("查找窗格", PaletteAction::QuickPaneSwitch),
            ("新建标签页", PaletteAction::NewTab),
            ("上一个标签页", PaletteAction::PrevTab),
            ("下一个标签", PaletteAction::NextTab),
            ("最近标签", PaletteAction::RecentTab),
            ("左右分屏", PaletteAction::SplitVertical),
            ("上下　分屏", PaletteAction::SplitHorizontal),
            ("缩放窗格", PaletteAction::ZoomPane),
            ("交换分屏", PaletteAction::SwapPanes),
            ("均分　窗格", PaletteAction::EqualizePanes),
            ("切换侧边栏", PaletteAction::ToggleSidebar),
            ("滚动到顶部", PaletteAction::ScrollToTop),
            ("滚到底部", PaletteAction::ScrollToBottom),
            ("上一个提示符", PaletteAction::PromptJumpPrev),
            ("下一提示符", PaletteAction::PromptJumpNext),
            ("放大字体", PaletteAction::ZoomIn),
            ("减小字号", PaletteAction::ZoomOut),
            ("重置字号", PaletteAction::ZoomReset),
            ("打开设置", PaletteAction::OpenSettings),
            ("> 快速选择", PaletteAction::QuickSelect),
        ] {
            palette.set_query(text);
            assert_eq!(palette.selected_action(), Some(action), "{text}");
        }
        for text in [
            "分屏",
            "左右分屏 1",
            "打开设置项",
            "查找\n文本",
            "跨块\u{200B}搜索",
            "关闭标签页",
            "?快速提取",
            "@快速提取",
            ":快速提取",
        ] {
            assert_eq!(chinese_terminal_action(text), None, "{text:?}");
        }
    }

    #[test]
    fn shortcut_queries_intersect_names_aliases_and_ids_without_reordering_them() {
        use PaletteAction::*;
        let mut palette = PaletteState::new();
        palette.open();
        for (query, action) in [
            ("key:CTRL+SHIFT+F", OpenSearch),
            ("　>　快捷键：Shift＋Control＋F　查找文本　", OpenSearch),
            ("跨块搜索 快捷键：f", BlockSearch),
            ("Shortcut:alt+ctrl search:replace:", OpenSearchReplace),
            ("focus key:ctrl+option left", FocusPaneLeft),
            ("pane: right resize key:arrowright", ResizePaneRight),
            ("key:ctrl+shift+alt resize pane left", ResizePaneLeft),
            ("key:unbound resume codex", ResumeCodex),
            ("切换窗格 快捷键：未绑定", QuickPaneSwitch),
            ("快捷键：已绑定 命令历史", CommandHistory),
            ("key:shift+home", ScrollToTop),
            ("key:ctrl+shift+slash", OpenHelp),
            ("key:ctrl+prior", PrevTab),
        ] {
            palette.set_query(query);
            assert_eq!(palette.selected_action(), Some(action), "{query}");
            let index = palette.filtered()[0].0;
            assert_eq!(palette.action_at(&palette.epoch(), index), Some(action));
        }
        palette.set_query("key:f");
        assert_eq!(
            palette
                .filtered_rows()
                .map(|(_, item)| item.action)
                .collect::<Vec<_>>(),
            [OpenSearch, BlockSearch]
        );
        palette.set_query("key:ctrl+shift+f 跨块搜索");
        assert_eq!(palette.selected_action(), None);
        palette.set_query("key:bound");
        let bound = palette.result_count();
        palette.set_query("key:unbound");
        assert_eq!(palette.result_count() + bound, palette.all.len());
        assert!(palette
            .filtered_rows()
            .all(|(i, _)| palette.shortcut_label(*i).is_none()));
        palette.set_query("快捷键");
        assert_eq!(palette.selected_action(), Some(OpenHelp));
    }

    #[test]
    fn shortcut_exclusions_preserve_name_ranking_and_distinguish_unbound_rows() {
        use PaletteAction::*;
        let mut palette = PaletteState::new();
        palette.open();
        for (query, action) in [
            ("key:f -key:alt", OpenSearch),
            ("　>　－快捷键：Shift　快捷键：f　", BlockSearch),
            ("-key:ctrl+alt+f key:f", OpenSearch),
            ("-Shortcut:ctrl+shift+f 跨块搜索", BlockSearch),
            ("pane: right -key:shift key:ctrl+alt", FocusPaneRight),
            (
                "pane: right key:ctrl+alt -key:ctrl+alt+right",
                ResizePaneRight,
            ),
            ("-key:shift -key:alt 切换窗格", QuickPaneSwitch),
        ] {
            palette.set_query(query);
            assert_eq!(palette.selected_action(), Some(action), "{query}");
            assert!(palette.filtering_shortcuts());
        }
        for (field, inverse) in [("bound", "unbound"), ("unbound", "bound")] {
            palette.set_query(format!("key:{field}"));
            let expected = palette.filtered_indices.clone();
            assert!(!expected.is_empty());
            palette.set_query(format!("-key:{inverse}"));
            assert_eq!(palette.filtered_indices, expected);
        }
        for query in [
            "key:f -key:shift -key:alt",
            "-key:bound -key:unbound",
            "key:unbound -key:unbound",
            "key:bound -key:bound",
        ] {
            palette.set_query(query);
            assert_eq!(palette.selected_action(), None, "{query}");
            assert_eq!(palette.command_error, None);
        }
    }

    #[test]
    fn excluded_aliases_cannot_qualify_another_chord_or_hide_later_labels() {
        let mut palette = PaletteState::new();
        palette.open();
        let epoch = palette.epoch();
        let custom = KeyBindings::from_toml_with_diagnostics(
            r#"
            "ctrl+shift+f" = "unbind"
            "ctrl+f2" = "search:open"
            "ctrl+f3" = "search:open"
            "ctrl+f4" = "search:open"
            "super+enter" = "search:open"
            "#,
        )
        .unwrap();
        assert!(custom.diagnostics.is_empty());
        palette.update_bindings(&custom.bindings);
        palette.set_query("search:open -key:ctrl");
        let find = palette.filtered()[0].0;
        assert_eq!(palette.shortcut_label(find).as_deref(), Some("Super+Enter"));
        palette.set_query("search:open key:ctrl -key:f2 -key:ctrl+f4");
        assert_eq!(palette.shortcut_label(find).as_deref(), Some("Ctrl+F3"));
        palette.set_query("search:open key:ctrl -key:f2 -key:f3 -key:f4");
        assert_eq!(palette.action_at(&epoch, find), None);
        assert_eq!(palette.selected_action(), None);
        palette.set_query("search:open -key:ctrl");
        assert_eq!(palette.selected_action(), Some(PaletteAction::OpenSearch));
        palette.update_bindings(&KeyBindings::default_bindings());
        assert_eq!(palette.action_at(&epoch, find), None);
        assert_eq!(palette.selected_action(), None);
        palette.update_bindings(&custom.bindings);
        assert_eq!(palette.shortcut_label(find).as_deref(), Some("Super+Enter"));
        assert_eq!(palette.selected_action(), Some(PaletteAction::OpenSearch));
    }

    #[test]
    fn hot_reload_updates_all_aliases_before_the_label_cap_and_retires_stale_clicks() {
        let mut palette = PaletteState::new();
        palette.open();
        let epoch = palette.epoch();
        palette.set_query("key:ctrl+shift+f");
        let find = palette.filtered()[0].0;
        let loaded = KeyBindings::from_toml_with_diagnostics(
            r#"
            "ctrl+shift+f" = "unbind"
            "f2" = "search:open"
            "f3" = "search:open"
            "f4" = "search:open"
            "cmd+return" = "search:open"
            "ctrl+shift+h" = "edit:paste"
        "#,
        )
        .unwrap();
        assert!(loaded.diagnostics.is_empty());
        palette.update_bindings(&loaded.bindings);
        assert!(palette.accepts_epoch(&epoch));
        assert_eq!(palette.selected_action(), None);
        assert_eq!(palette.action_at(&epoch, find), None);
        palette.set_query("search:open");
        assert_eq!(
            palette.shortcut_label(find).as_deref(),
            Some("F2 / F3 / F4")
        );
        for query in ["key:win+enter", "key:super", "key:Return"] {
            palette.set_query(query);
            assert_eq!(palette.result_count(), 1, "{query}");
            assert_eq!(palette.selected_action(), Some(PaletteAction::OpenSearch));
            assert_eq!(palette.shortcut_label(find).as_deref(), Some("Super+Enter"));
        }
        palette.set_query("key:ctrl+shift+h");
        assert_eq!(palette.result_count(), 1);
        assert_eq!(palette.selected_action(), Some(PaletteAction::Paste));
        palette.set_query("key:unbound 命令历史");
        assert_eq!(
            palette.selected_action(),
            Some(PaletteAction::CommandHistory)
        );
        palette.update_bindings(&KeyBindings::default_bindings());
        assert_eq!(palette.selected_action(), None);
    }

    #[test]
    fn rejected_invalid_or_unmatched_shortcuts_cannot_activate_an_old_row() {
        let mut palette = PaletteState::new();
        palette.open();
        let epoch = palette.epoch();
        let token = palette.begin_opening_paste().unwrap();
        assert_eq!(palette.action_at(&epoch, 0), None);
        assert_eq!(palette.selected_action(), None);
        assert!(!palette.finish_opening_paste(&token, Some("key:ctrl+sh\nift+f".into())));
        assert_eq!(palette.selected_action(), None);
        for invalid in [
            "key:",
            "快捷键：",
            "key:ctrl+",
            "key:f25",
            "key:shift+shift",
            "key:ctrl -key:",
            "－快捷键：",
            "-key:ctrl+",
            "-shortcut:ctrl+\nalt",
            "key:ctrl -key:shift+shift",
            &format!("{}-key:alt", " ".repeat(MAX_PALETTE_QUERY_BYTES)),
            "find key:ctrl shortcut:shift",
            "key:ctrl+f",
            "key:ctrl+shift+alt+super+f",
            "key:ctrl+sh\nift+f",
            "key:ctrl+sh\u{202e}ift+f",
            "key:ctrl+sh\u{fffd}ift+f",
            &format!(
                "key:ctrl+shift+f {}missing",
                " ".repeat(MAX_PALETTE_QUERY_BYTES)
            ),
        ] {
            palette.set_query("key:ctrl+shift+f");
            let old = palette.filtered()[0].0;
            palette.set_query(invalid);
            palette.select_next();
            palette.select_prev();
            assert_eq!(palette.result_count(), 0, "{invalid}");
            assert_eq!(palette.selected_action(), None);
            assert_eq!(palette.action_at(&epoch, old), None);
            assert_ne!(palette.empty_command_hint(), "No commands match");
        }
        assert!(palette.set_query("key:ctrl+shift+f"));
        assert_eq!(palette.selected_action(), Some(PaletteAction::OpenSearch));
    }

    #[test]
    fn quick_select_keeps_literal_shortcut_fields_and_marks_on_rebind() {
        let mut palette = PaletteState::new();
        palette.open();
        palette.set_query("key:ctrl");
        let mut picker = crate::quick_select::QuickSelect::new();
        picker.scan("https://example.com/key:ctrl https://example.com/other");
        palette.set_quick_select(picker);
        assert!(!palette.filtering_shortcuts());
        assert!(palette.mark_quick(MarkAction::ToggleAt(0)));
        let revision = palette.quick_revision();
        palette.update_bindings(&KeyBindings::new());
        assert_eq!(
            palette
                .copy_matches(
                    &palette.quick_epoch(),
                    &revision,
                    palette.query(),
                    MatchFormat::Lines
                )
                .as_deref(),
            Some("https://example.com/key:ctrl")
        );
        assert_eq!(palette.result_count(), 1);
        assert_eq!(palette.selected_action(), None);
    }

    #[test]
    fn every_configurable_action_can_be_found_by_its_id_even_when_unbound() {
        let mut palette = PaletteState::new();
        palette.open();
        let epoch = palette.epoch();
        for index in 0..palette.all.len() {
            let item = palette.all[index];
            let Some(id) = item.binding else { continue };
            palette.set_query(id);
            assert_eq!(palette.selected_action(), Some(item.action), "{id}");
            assert_eq!(palette.action_at(&epoch, index), Some(item.action));
        }
    }

    #[test]
    fn command_id_prefixes_and_terms_narrow_without_changing_row_identity() {
        let mut palette = PaletteState::new();
        palette.open();
        let epoch = palette.epoch();
        palette.record_use(PaletteAction::BlockExportSelectedJson);
        for query in [
            "block:export_ json",
            "block: json export",
            "> BLOCK：  EXPORT  JSON ",
            "　>　block：　json　export　",
        ] {
            palette.set_query(query);
            assert_eq!(palette.query(), query.replace('　', " "));
            assert_eq!(
                palette
                    .filtered()
                    .iter()
                    .map(|(_, item)| item.action)
                    .collect::<Vec<_>>(),
                [
                    PaletteAction::BlockExportSessionJson,
                    PaletteAction::BlockExportSelectedJson
                ],
                "{query}"
            );
        }
        let stale = palette.filtered()[0].0;
        palette.set_query("pane: right focus");
        assert_eq!(palette.result_count(), 1);
        assert_eq!(
            palette.selected_action(),
            Some(PaletteAction::FocusPaneRight)
        );
        assert_eq!(palette.action_at(&epoch, stale), None);
        palette.set_query("agent：resume：");
        assert_eq!(palette.result_count(), 2);
        assert_eq!(palette.selected_action(), Some(PaletteAction::ResumeCodex));
        palette.select_next();
        assert_eq!(palette.selected_action(), Some(PaletteAction::ResumeAgy));
        palette.set_query("agent:resume:extra");
        assert_eq!(palette.selected_action(), None);
        palette.set_query("session:");
        assert!(palette.result_count() > 1);
        assert!(palette
            .filtered()
            .iter()
            .all(|(_, item)| item.binding.unwrap().starts_with("session:")));
        palette.set_query("Ask AI: Generate Command");
        assert_eq!(
            palette.selected_action(),
            Some(PaletteAction::AskAiGenerate)
        );
        palette.set_query("");
        assert_eq!(
            palette.selected_action(),
            Some(PaletteAction::BlockExportSelectedJson)
        );
    }

    #[test]
    fn command_ids_enter_through_paste_but_stay_literal_in_quick_select() {
        let mut palette = PaletteState::new();
        palette.open();
        let token = palette.begin_opening_paste().unwrap();
        assert!(palette.finish_opening_paste(&token, Some("edit:quick_select".into())));
        assert_eq!(palette.selected_action(), Some(PaletteAction::QuickSelect));
        let mut picker = crate::quick_select::QuickSelect::new();
        picker.scan("https://example.org/edit:quick_select https://example.org/other");
        palette.set_quick_select(picker);
        assert_eq!(palette.selected_action(), None);
        assert_eq!(
            palette
                .copy_matches(
                    &palette.quick_epoch(),
                    &palette.quick_revision(),
                    palette.query(),
                    MatchFormat::Lines
                )
                .as_deref(),
            Some("https://example.org/edit:quick_select")
        );
    }

    #[test]
    fn localized_agent_verbs_require_a_complete_destination() {
        for text in [
            "新建",
            "新建Codex继续",
            "Codex IDE恢复",
            "Codex --continue",
            "agy --continue打开",
            "Codex\n新建",
            "Codex CLI 新建 项目",
            "打开 Codex IDE extra",
            "继续 agy --continue",
            "恢复codex 项目",
            "恢复claude",
            "新建opencode extra",
            "kimi --continue",
            "恢复\ncodex",
            "? 新建 agy",
        ] {
            assert_eq!(preferred_cli_action(text), None, "{text:?}");
        }
    }

    #[test]
    fn codex_sidebar_is_searchable_separately_from_launch() {
        let mut palette = PaletteState::new();
        palette.open();
        for query in [
            "codex",
            "codex cli",
            "codex sidebar",
            "Codex CLI conversations",
            "Show Codex CLI conversations",
        ] {
            palette.set_query(query);
            assert_eq!(palette.selected_action(), Some(PaletteAction::ShowCodexCli));
        }
        for query in ["codex ide", "Show Codex IDE"] {
            palette.set_query(query);
            assert_eq!(palette.selected_action(), Some(PaletteAction::ShowCodexIde));
        }
        for query in [
            "open codex",
            "Open Codex in new tab",
            "open codex cli in new tab",
        ] {
            palette.set_query(query);
            assert_eq!(
                palette.selected_action(),
                Some(PaletteAction::LaunchCodex),
                "{query}"
            );
        }
        for (query, action) in [
            ("新建Codex CLI", PaletteAction::LaunchCodex),
            ("打开Claude", PaletteAction::LaunchClaude),
            ("> new claude cli", PaletteAction::LaunchClaude),
            ("新建 OpenCode", PaletteAction::LaunchOpenCode),
            ("OpenCode CLI open", PaletteAction::LaunchOpenCode),
            ("Kimi CLI打开", PaletteAction::LaunchKimi),
            ("KIMI NEW", PaletteAction::LaunchKimi),
            ("恢复 Codex", PaletteAction::ResumeCodex),
            ("打开 AGY", PaletteAction::LaunchAgy),
            ("继续Antigravity CLI", PaletteAction::ResumeAgy),
            ("打开Codex IDE", PaletteAction::ShowCodexIde),
            ("Codex CLI新建", PaletteAction::LaunchCodex),
            ("AGY 打开", PaletteAction::LaunchAgy),
            ("Codex继续", PaletteAction::ResumeCodex),
            ("Antigravity CLI 恢复", PaletteAction::ResumeAgy),
            ("Codex IDE打开", PaletteAction::ShowCodexIde),
            ("continue codex", PaletteAction::ResumeCodex),
            ("codex cli continue", PaletteAction::ResumeCodex),
            ("new codex", PaletteAction::LaunchCodex),
            ("codex new", PaletteAction::LaunchCodex),
            ("new agy", PaletteAction::LaunchAgy),
            ("antigravity", PaletteAction::LaunchAgy),
            ("Open Antigravity CLI", PaletteAction::LaunchAgy),
            ("agy resume", PaletteAction::ResumeAgy),
            ("resume antigravity", PaletteAction::ResumeAgy),
            ("agy --continue", PaletteAction::ResumeAgy),
            ("codex resume", PaletteAction::ResumeCodex),
            ("codex --last", PaletteAction::ResumeCodex),
            ("codex cli resume", PaletteAction::ResumeCodex),
            ("Codex resume --last", PaletteAction::ResumeCodex),
            ("open codex ide", PaletteAction::ShowCodexIde),
            ("new tab", PaletteAction::NewTab),
            ("resume agy", PaletteAction::ResumeAgy),
            ("resume codex", PaletteAction::ResumeCodex),
        ] {
            palette.set_query(query);
            assert_eq!(palette.selected_action(), Some(action), "{query}");
        }
        for query in ["agy", "open agy", "open agy cli", "Open agy CLI in new tab"] {
            palette.set_query(query);
            assert_eq!(
                palette.selected_action(),
                Some(PaletteAction::LaunchAgy),
                "{query}"
            );
        }
    }

    #[test]
    fn quick_select_reserves_identities_for_the_entire_snapshot_and_resets_incoming_marks() {
        let mut picker = crate::quick_select::QuickSelect::new();
        for n in 0..160 {
            picker.scan(&format!("./entry/{n}.rs"));
        }
        let last = picker.snapshot_len() - 1;
        assert!(picker.toggle_visible());
        picker.filter("type:uuid");
        assert_eq!(picker.len(), 0);
        let mut palette = PaletteState::new();
        palette.open();
        palette.set_quick_select(picker);
        assert_eq!(palette.quick_select.as_ref().unwrap().marked_count(), 0);
        let identity = palette.row_identity(last).unwrap();
        palette.set_query(format!("name:{last}.rs"));
        assert!(palette.mark_quick(MarkAction::ToggleAt(0)));
        let picker = palette.quick_select.as_ref().unwrap();
        assert_eq!(picker.visible_marked_count(), 1);
        assert!(picker.is_marked(last));
        assert!(std::sync::Arc::ptr_eq(
            &identity,
            &palette.row_identity(last).unwrap()
        ));
    }

    fn quick_review_palette() -> PaletteState {
        let mut palette = PaletteState::new();
        palette.open();
        let mut picker = crate::quick_select::QuickSelect::new();
        picker.scan("https://docs.example/read ./a.rs:2 ./b.rs:4 ./c.rs:6 ./skip.md");
        palette.set_quick_select(picker);
        palette
    }

    #[test]
    fn quick_review_preserves_query_and_selection_while_unchecking_hidden_marks() {
        use MarkAction::*;
        let mut palette = quick_review_palette();
        assert!(!palette.mark_quick(ToggleReview));
        palette.set_query("type:url");
        assert!(palette.mark_quick(ToggleAt(0)));
        let query = "后缀：rs";
        palette.set_query(query);
        assert!(palette.mark_quick(ToggleVisible));
        palette.select_next();
        let epoch = palette.quick_epoch();
        let before = palette.quick_revision();
        let rebuilds = palette.rebuild_count;
        assert!(palette.mark_matches(&epoch, &before, query, ToggleReview));
        assert_eq!(palette.result_count(), 4);
        assert_eq!(palette.selected, 2);
        let picker = palette.quick_select.as_ref().unwrap();
        assert_eq!(picker.status(), "4 marked");
        assert_eq!(
            picker.copy_at(palette.selected).as_deref(),
            Some("./b.rs:4")
        );
        assert_eq!(picker.copy_row(4), None);
        assert_eq!(
            picker.copy_row(0).as_deref(),
            Some("https://docs.example/read")
        );
        assert_eq!(
            picker.copy_paths().as_deref(),
            Some("./a.rs\n./b.rs\n./c.rs")
        );
        assert_eq!(
            picker.copy_args().as_deref(),
            Some("'./a.rs' './b.rs' './c.rs'")
        );
        assert_eq!(
            picker.copy_json().as_deref(),
            Some(r#"["https://docs.example/read","./a.rs:2","./b.rs:4","./c.rs:6"]"#)
        );
        let active = palette.quick_revision();
        assert!(!palette.mark_matches(&epoch, &before, query, ToggleVisible));
        assert!(!palette.mark_quick(ToggleRow(4)));
        assert!(palette.mark_matches(&epoch, &active, query, ToggleRow(0)));
        assert_eq!(palette.selected, 1);
        assert_eq!(palette.copy_at_row(&epoch, 0), None);
        assert!(palette.mark_quick(ToggleAt(1)));
        assert_eq!(palette.selected, 1);
        assert_eq!(
            palette.quick_select.as_ref().unwrap().copy_at(1).as_deref(),
            Some("./c.rs:6")
        );
        assert!(palette.mark_quick(ToggleAt(1)));
        assert_eq!(palette.selected, 0);
        assert!(palette.mark_quick(ToggleReview));
        assert_eq!(palette.query(), query);
        assert_eq!(palette.selected, 1);
        assert_eq!(palette.result_count(), 3);
        assert_eq!(palette.rebuild_count, rebuilds);
        let picker = palette.quick_select.as_ref().unwrap();
        assert_eq!(
            picker.copy_at(palette.selected).as_deref(),
            Some("./b.rs:4")
        );
        assert_eq!(picker.copy_all().as_deref(), Some("./a.rs:2"));
        for format in MATCH_FORMATS {
            assert_eq!(palette.copy_matches(&epoch, &active, query, format), None);
            assert_eq!(palette.copy_matches(&epoch, &before, query, format), None);
        }
    }

    #[test]
    fn quick_review_empty_never_copies_the_paused_query() {
        use MarkAction::*;
        for action in [ToggleVisible, Clear, ToggleAt(0), ToggleRow(1)] {
            let mut palette = quick_review_palette();
            assert!(palette.mark_quick(ToggleRow(1)));
            assert!(palette.mark_quick(ToggleReview));
            assert!(palette.mark_quick(action));
            assert!(palette.begin_opening_paste().is_none());
            assert_eq!(palette.result_count(), 0);
            assert_eq!(palette.selected, 0);
            let picker = palette.quick_select.as_ref().unwrap();
            assert!(picker.reviewing());
            assert_eq!(picker.results().len(), 0);
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_row(1), None);
            assert!(!picker.has_matches());
            assert!(!picker.has_paths());
            assert!(!palette.mark_quick(ToggleVisible));
            for format in MATCH_FORMATS {
                assert_eq!(
                    palette.copy_matches(
                        &palette.quick_epoch(),
                        &palette.quick_revision(),
                        "",
                        format
                    ),
                    None
                );
            }
            assert!(palette.mark_quick(ToggleReview));
            assert_eq!(palette.result_count(), 5);
        }
    }

    #[test]
    fn quick_review_invalid_edits_refresh_and_recovery_never_reuse_old_actions() {
        use MarkAction::*;
        let mut palette = quick_review_palette();
        assert!(palette.mark_quick(ToggleRow(1)));
        palette.set_query("type:uuid");
        assert_eq!(palette.result_count(), 0);
        assert!(palette.mark_quick(ToggleReview));
        assert_eq!(palette.result_count(), 1);
        for invalid in ["type:", "type:p\nath"] {
            palette.set_query(invalid);
            assert!(!palette.mark_quick(ToggleReview));
            let picker = palette.quick_select.as_ref().unwrap();
            assert_eq!(picker.marked_count(), 1);
            assert_eq!(picker.copy_all(), None);
            assert!(!picker.reviewing());
            palette.set_query("type:url");
            assert_eq!(palette.result_count(), 1);
            assert!(palette.mark_quick(ToggleReview));
        }
        palette.set_query("type:path");
        assert_eq!(palette.result_count(), 4);
        assert!(palette.mark_quick(ToggleReview));
        let epoch = palette.quick_epoch();
        let review = palette.quick_revision();
        let mut fresh = crate::quick_select::QuickSelect::new();
        fresh.scan("./fresh.rs");
        palette.set_quick_select(fresh);
        assert!(!palette.mark_matches(&epoch, &review, "type:path", ToggleReview));
        let picker = palette.quick_select.as_ref().unwrap();
        assert!(!picker.reviewing());
        assert_eq!(picker.marked_count(), 0);
        assert_eq!(picker.copy_all().as_deref(), Some("./fresh.rs"));
    }

    #[test]
    fn quick_select_guards_delayed_mark_and_bulk_callbacks_without_retargeting_rows() {
        use MarkAction::*;
        let mut palette = PaletteState::new();
        palette.open();
        let mut picker = crate::quick_select::QuickSelect::new();
        picker.scan("./a.rs:2 https://site/b ./c.rs:1");
        palette.set_quick_select(picker);
        let epoch = palette.quick_epoch();
        let row = palette.row_identity(2).unwrap();
        let query = "type:path";
        palette.set_query(query);
        let before = palette.quick_revision();
        let rebuilds = palette.rebuild_count;
        palette.select_next();
        assert!(!palette.mark_matches(&epoch, &before, "", ToggleVisible));
        assert!(!palette.mark_matches(&epoch, &before, query, ToggleRow(1)));
        assert!(palette.mark_matches(&epoch, &before, query, ToggleRow(2)));
        assert_eq!(palette.selected, 1);
        assert_eq!(palette.rebuild_count, rebuilds);
        assert!(std::sync::Arc::ptr_eq(
            &row,
            &palette.row_identity(2).unwrap()
        ));
        assert!(!palette.mark_matches(&epoch, &before, query, ToggleRow(2)));
        assert_eq!(palette.copy_at_row(&epoch, 0).as_deref(), Some("./a.rs:2"));
        for format in MATCH_FORMATS {
            assert_eq!(palette.copy_matches(&epoch, &before, query, format), None);
        }
        let marked = palette.quick_revision();
        assert_eq!(
            palette
                .copy_matches(&epoch, &marked, query, MatchFormat::Paths)
                .as_deref(),
            Some("./c.rs")
        );
        assert_eq!(
            palette
                .copy_matches(&epoch, &marked, query, MatchFormat::FileNames)
                .as_deref(),
            Some("c.rs")
        );
        palette.set_query("type:uuid");
        assert_eq!(palette.result_count(), 0);
        assert_eq!(
            palette
                .copy_matches(
                    &epoch,
                    &palette.quick_revision(),
                    "type:uuid",
                    MatchFormat::Lines
                )
                .as_deref(),
            Some("./c.rs:1")
        );
        assert_eq!(
            palette
                .copy_matches(
                    &epoch,
                    &palette.quick_revision(),
                    "type:uuid",
                    MatchFormat::Args
                )
                .as_deref(),
            Some("'./c.rs'")
        );
        palette.set_query(query);
        // Returning to the same query or same marks does not revive a gesture.
        assert!(!palette.mark_matches(&epoch, &marked, query, Clear));
        let current = palette.quick_revision();
        assert!(palette.mark_quick(ToggleAt(palette.selected)));
        assert!(palette.mark_quick(ToggleAt(palette.selected)));
        assert_eq!(
            palette.copy_matches(&epoch, &current, query, MatchFormat::Lines),
            None
        );
        assert!(!palette.mark_matches(&epoch, &current, query, ToggleVisible));
        assert!(palette.mark_matches(&epoch, &palette.quick_revision(), query, Clear));
        assert_eq!(palette.quick_select.as_ref().unwrap().marked_count(), 0);
    }

    #[test]
    fn quick_select_rejection_suspends_marks_and_refresh_or_reopen_discards_them() {
        use crate::quick_select::QuickSelect;
        use MarkAction::*;
        let snapshot = || {
            let mut picker = QuickSelect::new();
            picker.scan("./one.rs ./two.rs");
            picker
        };
        let mut palette = PaletteState::new();
        palette.open();
        palette.set_quick_select(snapshot());
        let epoch = palette.quick_epoch();
        assert!(palette.mark_quick(ToggleAt(1)));
        let marked = palette.quick_revision();
        assert!(!palette.set_query("dir:a\nb"));
        assert!(!palette.mark_quick(ToggleVisible));
        assert!(!palette.mark_quick(ToggleAt(0)));
        assert_eq!(palette.quick_select.as_ref().unwrap().marked_count(), 1);
        assert!(palette.set_query(""));
        assert_eq!(
            palette.copy_matches(&epoch, &marked, "", MatchFormat::Json),
            None
        );
        assert_eq!(
            MatchFormat::Lines
                .copy(palette.quick_select.as_ref().unwrap())
                .as_deref(),
            Some("./two.rs")
        );
        palette.set_query("dir:");
        assert!(palette.mark_quick(Clear));
        assert!(!palette.mark_quick(Clear));
        palette.set_query("");
        assert!(palette.mark_quick(ToggleVisible));
        let revision = palette.quick_revision();
        palette.set_quick_select(snapshot());
        assert_eq!(palette.quick_select.as_ref().unwrap().marked_count(), 0);
        assert!(!palette.mark_matches(&epoch, &revision, "", ToggleVisible));
        assert!(palette.mark_quick(ToggleAt(0)));
        palette.set_quick_select(QuickSelect::unavailable());
        assert!(!palette.mark_quick(ToggleVisible));
        assert!(!palette.quick_select.as_ref().unwrap().has_matches());
        palette.set_quick_select(snapshot());
        assert!(palette.mark_quick(ToggleAt(0)));
        palette.open();
        assert!(!palette.mark_quick(ToggleAt(0)));
        palette.set_quick_select(snapshot());
        assert_eq!(palette.quick_select.as_ref().unwrap().marked_count(), 0);
    }

    #[test]
    fn quick_select_only_normalizes_ideographic_spaces_between_terms() {
        let mut palette = PaletteState::new();
        palette.open();
        let mut picker = crate::quick_select::QuickSelect::new();
        picker.scan(r#""./My Project/Release Notes.md:5" "./dist/Release Notes.md:9""#);
        palette.set_quick_select(picker);
        let epoch = palette.quick_epoch();
        assert!(palette.set_query("类型：路径　-目录：dist　文件名：「Release Notes.md」"));
        let accepted = "类型：路径 -目录：dist 文件名：「Release Notes.md」";
        assert_eq!(palette.query(), accepted);
        for invalid in [
            "目录：“My　Project”",
            r#"-name:"Release　Notes.md""#,
            r#"src" -NAME:"Release　Notes.md""#,
            "『Release　Notes』",
            "目录：「My　Project」",
            "-dir:di\u{200b}st",
            "-dir:di\u{fffd}st",
            "-dir:di\nst",
        ] {
            assert!(!palette.set_query(invalid));
            assert_eq!(palette.query(), accepted);
            let picker = palette.quick_select.as_ref().unwrap();
            assert_eq!(picker.filter_error(), Some("Filter rejected"));
            assert!(picker.filter_hint().is_some());
            assert!(!picker.has_paths());
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(palette.copy_at_row(&epoch, 0), None);
            for format in MATCH_FORMATS {
                assert_eq!(
                    palette.copy_matches(&epoch, &palette.quick_revision(), accepted, format),
                    None
                );
            }
            assert!(palette.set_query(accepted));
            assert_eq!(
                palette
                    .copy_matches(
                        &epoch,
                        &palette.quick_revision(),
                        accepted,
                        MatchFormat::Paths
                    )
                    .as_deref(),
                Some("./My Project/Release Notes.md")
            );
        }
    }

    #[test]
    fn quick_select_never_copies_a_truncated_filter_even_after_refresh() {
        let snapshot = || {
            let mut picker = crate::quick_select::QuickSelect::new();
            picker.scan("./src/a.rs ./dist/b.rs");
            picker
        };
        let mut palette = PaletteState::new();
        palette.open();
        palette.set_quick_select(snapshot());
        let full = format!("{:<width$}", "type:path", width = MAX_PALETTE_QUERY_BYTES);
        assert!(!palette.set_query(format!("{full}-dir:dist")));
        assert_eq!(palette.query(), "");
        assert_eq!(palette.result_count(), 0);
        palette.set_quick_select(crate::quick_select::QuickSelect::unavailable());
        palette.set_quick_select(snapshot());
        assert_eq!(palette.result_count(), 0);
        assert!(palette.set_query(&full));
        assert_eq!(palette.result_count(), 2);
        assert!(!palette.push_query_text("界"));
        assert_eq!(palette.result_count(), 0);
        assert!(palette.backspace());
        assert_eq!(palette.result_count(), 2);
        assert!(!palette.set_query("\u{fffd}"));
        palette.close();
        palette.open();
        assert!(palette.selected_action().is_some());
        palette.set_quick_select(snapshot());
        assert_eq!(palette.result_count(), 2);
    }

    #[test]
    fn quick_select_refresh_replaces_row_and_bulk_actions_without_losing_filter_or_focus() {
        let mut palette = PaletteState::new();
        palette.open();
        let opening = palette.epoch();
        palette.bind_greeting_target(Some(21));
        let mut old = crate::quick_select::QuickSelect::new();
        old.scan("./old.rs:12 /tmp/old.txt");
        palette.set_quick_select(old);
        let epoch = palette.quick_epoch();
        palette.set_query("line:12");
        assert_eq!(
            palette.copy_at_row(&epoch, 0).as_deref(),
            Some("./old.rs:12")
        );
        let mut fresh = crate::quick_select::QuickSelect::new();
        fresh.scan("./new.rs:12 ./other.rs:4");
        palette.set_quick_select(fresh);
        assert!(palette.accepts_epoch(&opening));
        assert_eq!(palette.greeting_target(), Some(21));
        assert_eq!(palette.query(), "line:12");
        assert_eq!(palette.result_count(), 1);
        assert!(!palette.accepts_quick_epoch(&epoch));
        assert_eq!(palette.copy_at_row(&epoch, 0), None);
        for format in MATCH_FORMATS {
            assert_eq!(
                palette.copy_matches(&epoch, &palette.quick_revision(), "line:12", format),
                None
            );
        }
        let epoch = palette.quick_epoch();
        assert_eq!(
            palette.copy_at_row(&epoch, 0).as_deref(),
            Some("./new.rs:12")
        );
        assert_eq!(
            palette
                .copy_matches(
                    &epoch,
                    &palette.quick_revision(),
                    "line:12",
                    MatchFormat::Paths
                )
                .as_deref(),
            Some("./new.rs")
        );
        palette.set_query("line:4");
        assert_eq!(
            palette.copy_matches(
                &epoch,
                &palette.quick_revision(),
                "line:12",
                MatchFormat::Paths
            ),
            None
        );
        palette.set_query("line:12");
        palette.set_quick_select(crate::quick_select::QuickSelect::unavailable());
        assert_eq!(palette.result_count(), 0);
        assert_eq!(palette.copy_at_row(&epoch, 0), None);
        assert_eq!(palette.query(), "line:12");
    }

    #[test]
    fn quick_select_preserves_real_rows_but_rejects_stale_clicks_and_commands() {
        let mut palette = PaletteState::new();
        let mut picker = crate::quick_select::QuickSelect::new();
        picker.scan("/tmp/a https://example.test/?x=1 ./b");
        palette.open();
        let opening = palette.epoch();
        palette.bind_greeting_target(Some(73));
        palette.set_quick_select(picker);
        let epoch = palette.quick_epoch();
        assert_eq!(palette.selected_action(), None);
        assert_eq!(palette.action_at(&opening, 0), None);
        palette.select_prev();
        assert_eq!(palette.selected, 2);
        let before = palette.row_identity(1).unwrap();
        palette.set_query("?x=");
        assert_eq!(palette.result_count(), 1);
        assert_eq!(palette.selected, 0);
        assert_eq!(palette.copy_at_row(&epoch, 0), None);
        assert_eq!(
            palette.copy_matches(&epoch, &palette.quick_revision(), "", MatchFormat::Lines),
            None
        );
        assert_eq!(
            palette.copy_matches(&epoch, &palette.quick_revision(), "", MatchFormat::Json),
            None
        );
        assert_eq!(
            palette
                .copy_matches(&epoch, &palette.quick_revision(), "?x=", MatchFormat::Json)
                .as_deref(),
            Some(r#"["https://example.test/?x=1"]"#)
        );
        assert_eq!(
            palette
                .copy_matches(&epoch, &palette.quick_revision(), "?x=", MatchFormat::Lines)
                .as_deref(),
            Some("https://example.test/?x=1")
        );
        assert_eq!(
            palette.copy_at_row(&epoch, 1).as_deref(),
            Some("https://example.test/?x=1")
        );
        assert!(std::sync::Arc::ptr_eq(
            &before,
            &palette.row_identity(1).unwrap()
        ));
        palette.close();
        assert_eq!(
            palette.copy_matches(&epoch, &palette.quick_revision(), "", MatchFormat::Lines),
            None
        );
        assert_eq!(
            palette.copy_matches(&epoch, &palette.quick_revision(), "", MatchFormat::Json),
            None
        );
        assert_eq!(palette.copy_at_row(&epoch, 1), None);
        assert_eq!(palette.query(), "");
        palette.open();
        assert!(palette.selected_action().is_some());
        assert!(palette.quick_select.is_none());
        assert!(!palette.accepts_epoch(&opening));
        assert!(!palette.accepts_quick_epoch(&epoch));
        assert!(palette.mru.is_empty());
    }

    #[test]
    fn repaint_navigation_and_activation_reuse_one_query_match() {
        let mut palette = PaletteState::new();
        palette.open();
        palette.set_query("pane");
        let matched = palette.rebuild_count;
        let expected = palette
            .filtered()
            .into_iter()
            .map(|(index, item)| (index, item.action))
            .collect::<Vec<_>>();
        assert!(expected.len() > 1);
        let epoch = palette.epoch();
        for _ in 0..100 {
            assert_eq!(
                palette
                    .filtered()
                    .into_iter()
                    .map(|(index, item)| (index, item.action))
                    .collect::<Vec<_>>(),
                expected
            );
            palette.select_next();
            let (index, action) = expected[palette.selected];
            assert_eq!(palette.selected_action(), Some(action));
            assert_eq!(palette.action_at(&epoch, index), Some(action));
            palette.select_prev();
        }
        assert_eq!(palette.rebuild_count, matched);
        palette.set_query("pane");
        assert_eq!(palette.selected, 0);
        palette.set_query("pane\u{202e}");
        assert_eq!(palette.query(), "pane");
        assert_eq!(palette.rebuild_count, matched);
        assert!(palette.backspace());
        assert_eq!(palette.rebuild_count, matched + 1);
    }

    #[test]
    fn mru_refreshes_empty_results_and_reopening_applies_updates_from_a_query() {
        let mut palette = PaletteState::new();
        palette.open();
        palette.record_use(PaletteAction::Copy);
        assert_eq!(palette.selected_action(), Some(PaletteAction::Copy));
        let matched = palette.rebuild_count;
        palette.record_use(PaletteAction::Copy);
        assert_eq!(palette.rebuild_count, matched);
        palette.set_query("pane");
        let matched = palette.rebuild_count;
        palette.record_use(PaletteAction::NewTab);
        assert_eq!(
            palette.rebuild_count, matched,
            "MRU does not alter fuzzy ranking"
        );
        let epoch = palette.epoch();
        palette.close();
        palette.open();
        assert_eq!(palette.query(), "");
        assert_eq!(palette.selected_action(), Some(PaletteAction::NewTab));
        assert_eq!(palette.filtered()[1].1.action, PaletteAction::Copy);
        assert!(!palette.accepts_epoch(&epoch));
        let indices = palette
            .filtered()
            .into_iter()
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        assert_eq!(indices.len(), palette.all.len());
        assert_eq!(
            indices
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            indices.len()
        );
    }

    #[test]
    fn eva_actions_are_searchable() {
        let mut palette = PaletteState::new();
        palette.open();
        for (name, action) in [
            ("Ask Eva", PaletteAction::EvaAsk),
            (
                "Explain selection with Eva",
                PaletteAction::EvaExplainSelection,
            ),
            ("Show what Eva needs from you", PaletteAction::EvaNeedsYou),
            ("Pause Eva cloud", PaletteAction::EvaPauseCloud),
        ] {
            palette.set_query(name);
            assert!(palette
                .filtered()
                .iter()
                .any(|(_, row)| row.name == name && row.action == action));
        }
    }

    #[test]
    fn row_identities_follow_all_items_while_query_and_navigation_preserve_opening() {
        let mut palette = PaletteState::new();
        palette.open();
        let opening = palette.epoch();
        let identities: Vec<_> = (0..palette.all.len())
            .map(|index| palette.row_identity(index).unwrap())
            .collect();
        for (left, identity) in identities.iter().enumerate() {
            for earlier in &identities[..left] {
                assert!(!std::sync::Arc::ptr_eq(identity, earlier));
            }
        }
        for query in ["", "close", "hello", "split", ""] {
            palette.set_query(query);
            palette.select_next();
            assert!(palette.accepts_epoch(&opening));
            for (index, _) in palette.filtered() {
                assert!(std::sync::Arc::ptr_eq(
                    &identities[index],
                    &palette.row_identity(index).unwrap()
                ));
            }
        }
        assert!(palette.row_identity(usize::MAX).is_none());
        palette.close();
        palette.open();
        assert!(!palette.accepts_epoch(&opening));
        assert!(std::sync::Arc::ptr_eq(
            &identities[0],
            &palette.row_identity(0).unwrap()
        ));
    }

    #[test]
    fn companion_action_is_unbound_by_default_and_target_survives_query_until_close() {
        let mut palette = PaletteState::new();
        palette.open();
        assert_eq!(palette.selected_action(), Some(PaletteAction::NewTab));
        palette.bind_greeting_target(Some(10));
        let epoch = palette.epoch();
        palette.set_query("greet companion");
        assert_eq!(
            palette.selected_action(),
            Some(PaletteAction::GreetCompanion)
        );
        let (index, item) = palette.filtered()[0];
        assert_eq!(item.binding, Some("organism:hello"));
        assert_eq!(
            item.shortcut_label(&crate::keybindings::KeyBindings::default_bindings()),
            None
        );
        assert!(item.shortcut.is_empty());
        assert_eq!(
            palette.action_at(&epoch, index),
            Some(PaletteAction::GreetCompanion)
        );
        assert_eq!(palette.greeting_target(), Some(10));
        palette.set_query("hello");
        assert_eq!(
            palette.selected_action(),
            Some(PaletteAction::GreetCompanion)
        );
        palette.close();
        assert_eq!(palette.greeting_target(), None);
        palette.open();
        palette.bind_greeting_target(Some(20));
        assert_eq!(palette.action_at(&epoch, index), None);
        assert_eq!(palette.greeting_target(), Some(20));
    }

    #[test]
    fn rendered_actions_cannot_survive_close_reopen_or_filter_removal() {
        let mut palette = PaletteState::new();
        palette.open();
        let epoch = palette.epoch();
        let index = palette
            .all
            .iter()
            .position(|item| item.action == PaletteAction::CloseTab)
            .unwrap();
        assert_eq!(
            palette.action_at(&epoch, index),
            Some(PaletteAction::CloseTab)
        );
        palette.close();
        assert_eq!(palette.action_at(&epoch, index), None);
        assert!(!palette.accepts_epoch(&epoch));
        palette.open();
        assert_eq!(palette.action_at(&epoch, index), None);
        let current = palette.epoch();
        palette.set_query("no-such-command-zzzzzz");
        assert_eq!(palette.action_at(&current, index), None);
        palette.set_query("");
        assert_eq!(
            palette.action_at(&current, index),
            Some(PaletteAction::CloseTab)
        );
        assert_eq!(palette.action_at(&current, usize::MAX), None);
    }

    #[test]
    fn valid_keyboard_and_mouse_selection_still_resolve_the_same_action() {
        let mut palette = PaletteState::new();
        palette.open();
        let epoch = palette.epoch();
        palette.select_next();
        let (index, item) = palette.filtered()[palette.selected];
        assert_eq!(palette.selected_action(), Some(item.action));
        assert_eq!(palette.action_at(&epoch, index), Some(item.action));
        palette.set_query("close");
        let (index, item) = palette.filtered()[palette.selected];
        assert_eq!(palette.selected_action(), Some(item.action));
        assert_eq!(palette.action_at(&epoch, index), Some(item.action));
        // Input updates retain the same opening identity; queued characters
        // from a single text-input widget are not discarded between redraws.
        assert!(palette.accepts_epoch(&epoch));
    }

    /// The hints the palette shows are read from the binding table rather
    /// than baked into the item list, so this now pins the DEFAULT table's
    /// rendering. The expected strings are unchanged — what changed is where
    /// they come from, and the two tests below prove the difference matters.
    #[test]
    fn shortcut_hints_follow_the_unified_default_contract() {
        let palette = PaletteState::new();
        let defaults = crate::keybindings::KeyBindings::default_bindings();
        let shortcut = |action| {
            palette
                .all
                .iter()
                .find(|item| item.action == action)
                .and_then(|item| item.shortcut_label(&defaults))
        };
        let cases = [
            (PaletteAction::SplitVertical, "Ctrl+Shift+E"),
            (PaletteAction::SplitHorizontal, "Ctrl+Shift+D"),
            (PaletteAction::FocusPaneLeft, "Ctrl+Alt+Left"),
            (PaletteAction::FocusPaneDown, "Ctrl+Alt+Down"),
            // Core's frozen modifier order is Ctrl+Shift+Alt+Super. The
            // hardcoded hints spelled these two "Ctrl+Alt+Shift+…", so the
            // palette printed a chord in an order the family's own renderer
            // never produces — the second thing reading the live table fixes.
            (PaletteAction::ResizePaneLeft, "Ctrl+Shift+Alt+Left"),
            (PaletteAction::ResizePaneDown, "Ctrl+Shift+Alt+Down"),
            (PaletteAction::ToggleSidebar, "Ctrl+\\"),
            (PaletteAction::ToggleAgent, "Ctrl+Alt+G"),
            (PaletteAction::ToggleAiChats, "Ctrl+Shift+Alt+A"),
            (PaletteAction::QuickTabSwitch, "Ctrl+Shift+L"),
            (PaletteAction::ZoomIn, "Ctrl+="),
            (PaletteAction::PromptJumpPrev, "Ctrl+Shift+Up"),
            (PaletteAction::PromptJumpNext, "Ctrl+Shift+Down"),
            (PaletteAction::CopyLastOutput, "Ctrl+Shift+G"),
            (PaletteAction::CommandHistory, "Ctrl+Shift+H"),
            (PaletteAction::OpenWorkflows, "Ctrl+Shift+M"),
            (PaletteAction::OpenSearchReplace, "Ctrl+Alt+R"),
            (PaletteAction::BlockSearch, "Ctrl+Alt+F"),
            (PaletteAction::BlockSelectAll, "Ctrl+Shift+A"),
            (PaletteAction::BlockClear, "Ctrl+Shift+K"),
            (PaletteAction::BlockReinputSelectedCommands, "Ctrl+Shift+I"),
            (PaletteAction::BlockToggleBookmark, "Ctrl+Shift+B"),
        ];
        for (action, expected) in cases {
            assert_eq!(shortcut(action).as_deref(), Some(expected), "{action:?}");
        }
    }

    #[test]
    fn previous_run_comparison_is_discoverable_and_independently_bindable() {
        use crate::keybindings::{Command, KeyBindings};
        let mut palette = PaletteState::new();
        palette.open();
        for query in [
            "Compare Output with Previous Run",
            "block: previous compare",
        ] {
            palette.set_query(query);
            assert_eq!(
                palette.selected_action(),
                Some(PaletteAction::BlockComparePrevious)
            );
        }
        let item = palette.filtered()[0].1;
        assert_eq!(item.binding, Some("block:compare_previous"));
        assert_eq!(item.shortcut_label(&KeyBindings::default_bindings()), None);
        let loaded =
            KeyBindings::from_toml_with_diagnostics("\"F8\" = \"block:compare_previous\"\n")
                .unwrap();
        assert!(loaded.diagnostics.is_empty());
        assert_eq!(
            loaded.bindings.get_command("f8"),
            Some(Command::BlockComparePrevious)
        );
        assert_eq!(item.shortcut_label(&loaded.bindings).as_deref(), Some("F8"));
        assert_eq!(
            loaded.bindings.shortcut_label("block:compare_selected"),
            None
        );
    }

    #[test]
    fn greeting_palette_hint_tracks_an_optional_custom_binding() {
        let palette = PaletteState::new();
        let item = palette
            .all
            .iter()
            .find(|item| item.action == PaletteAction::GreetCompanion)
            .unwrap();
        assert_eq!(item.binding, Some("organism:hello"));
        assert_eq!(
            item.shortcut_label(&crate::keybindings::KeyBindings::default_bindings()),
            None
        );
        let loaded = crate::keybindings::KeyBindings::from_toml_with_diagnostics(
            "\"F8\" = \"organism:hello\"\n",
        )
        .unwrap();
        assert_eq!(item.shortcut_label(&loaded.bindings).as_deref(), Some("F8"));
    }

    /// "Toggle Tasks Dashboard" runs the bindable `task:toggle`, so the row
    /// shows the live chord (and nothing once the user unbinds it).
    #[test]
    fn tasks_toggle_row_reads_its_live_chord() {
        let palette = PaletteState::new();
        let tasks = palette
            .all
            .iter()
            .find(|item| item.action == PaletteAction::ToggleTasks)
            .expect("the palette offers the Tasks toggle");
        assert_eq!(tasks.binding, Some("task:toggle"));
        let defaults = crate::keybindings::KeyBindings::default_bindings();
        assert_eq!(
            tasks.shortcut_label(&defaults).as_deref(),
            Some("Ctrl+Shift+Alt+T")
        );
        let mut unbound = defaults.clone();
        unbound.bindings.remove("ctrl+shift+alt+t");
        assert_eq!(tasks.shortcut_label(&unbound), None);
    }

    /// Every configurable item names a command the binding table can actually
    /// resolve. A typo here would silently print nothing beside the row.
    #[test]
    fn every_palette_binding_names_a_real_command() {
        for item in &PaletteState::new().all {
            let Some(command_id) = item.binding else {
                continue;
            };
            let command = command_id
                .parse::<crate::keybindings::Command>()
                .unwrap_or_else(|error| panic!("{}: {command_id} — {error}", item.name));
            assert_eq!(
                command.to_string(),
                command_id,
                "{} must spell its command id exactly as the table does",
                item.name
            );
        }
    }

    /// The point of reading the live table: a user who rebinds a command is
    /// shown their chord, and a user who unbinds one is shown nothing rather
    /// than the default they deliberately removed.
    #[test]
    fn palette_hints_follow_a_rebind_and_disappear_on_an_unbind() {
        let palette = PaletteState::new();
        let copy = palette
            .all
            .iter()
            .find(|item| item.action == PaletteAction::Copy)
            .expect("the palette offers Copy");

        let mut rebound = crate::keybindings::KeyBindings::default_bindings();
        rebound
            .bindings
            .retain(|_, command| command.as_str() != "edit:copy");
        assert_eq!(copy.shortcut_label(&rebound), None, "an unbound command");

        rebound
            .bindings
            .insert("ctrl+alt+y".to_string(), "edit:copy".to_string());
        assert_eq!(copy.shortcut_label(&rebound).as_deref(), Some("Ctrl+Alt+Y"));

        // An item with no configurable command at all keeps its literal hint:
        // `chrome_shortcut` owns those chords and no table can move them.
        let switcher = palette
            .all
            .iter()
            .find(|item| item.action == PaletteAction::QuickTabSwitch)
            .expect("the palette offers the tab switcher");
        assert_eq!(switcher.binding, None);
        assert_eq!(
            switcher.shortcut_label(&rebound).as_deref(),
            Some("Ctrl+Shift+L")
        );
    }

    /// The AI panel's hint is the one place frost prints this chord, and the
    /// family prints it in `jterm_core`'s frozen display order
    /// (Ctrl+Shift+Alt+Super). Deriving the expected string from the default
    /// binding keeps the hint, the table and forge's rendering of the same
    /// chord from drifting into three spellings of one key.
    #[test]
    fn the_ai_chat_hint_is_the_core_rendering_of_its_default_binding() {
        let defaults = crate::keybindings::KeyBindings::default_bindings();
        let binding = defaults
            .bindings
            .iter()
            .find(|(_, command)| command.as_str() == "ai_chat:toggle")
            .map(|(binding, _)| binding.clone())
            .expect("the AI chat panel has a default binding");
        let rendered = jterm_core::keybindings::parse(&binding)
            .expect("the default binding parses")
            .display();
        let hint = PaletteState::new()
            .all
            .iter()
            .find(|item| item.action == PaletteAction::ToggleAiChats)
            .and_then(|item| item.shortcut_label(&defaults))
            .expect("the palette offers the AI chats panel");
        assert_eq!(hint, rendered);
        assert_eq!(rendered, "Ctrl+Shift+Alt+A");
    }

    #[test]
    fn query_drops_controls_and_truncates_on_a_char_boundary() {
        let mut palette = PaletteState::new();
        palette.selected = 3;
        assert!(palette.push_query_text("ne\nw\u{1b}"));
        assert_eq!(palette.query, "new");
        assert_eq!(palette.selected, 0);
        assert!(!palette.push_query_text("\n"));
        assert_eq!(palette.query, "new");

        palette.set_query(format!("{}x", "界".repeat(MAX_PALETTE_QUERY_BYTES)));
        assert!(palette.query.len() <= MAX_PALETTE_QUERY_BYTES);
        assert!(palette.query.is_char_boundary(palette.query.len()));
        assert!(!palette.query.contains('x'));

        palette.set_query(format!("{}y", "x".repeat(MAX_PALETTE_QUERY_BYTES)));
        assert_eq!(palette.query.len(), MAX_PALETTE_QUERY_BYTES);
        assert!(!palette.query.contains('y'));
        let filled = palette.query.clone();
        assert!(!palette.push_query_text("z"));
        assert_eq!(palette.query, filled);
        assert!(palette.backspace());
        assert_eq!(palette.query.len(), filled.len() - 1);
        palette.set_query("keep");
        palette.set_query("new\u{202e}tab");
        assert_eq!(palette.query, "keep");
        assert!(!palette.query.contains('\u{202e}'));
        assert!(!palette.query.contains('\u{fffd}'));
        palette.set_query("new");
        assert!(!palette.filtered().is_empty());
        palette.set_query("new\u{fffd}tab");
        assert_eq!(palette.query, "new");
    }
}

#[cfg(test)]
mod new_tab_mode_tests {
    use super::*;
    #[test]
    fn new_tab_mode_palette_contract() {
        use crate::config::TerminalMode;
        use crate::keybindings::{Command, KeyBindings};
        let palette = PaletteState::new();
        let choices: Vec<_> = palette
            .all
            .iter()
            .filter_map(|item| match item.action {
                PaletteAction::NewTabMode(mode) => Some((item.name, mode, item.binding.unwrap())),
                _ => None,
            })
            .collect();
        assert_eq!(
            choices
                .iter()
                .map(|(label, mode, _)| (*label, *mode))
                .collect::<Vec<_>>(),
            vec![
                ("New Shell tab", TerminalMode::Shell),
                ("New Block tab", TerminalMode::Block),
                ("New Unified tab", TerminalMode::Unified),
                ("New Chat tab", TerminalMode::Chat),
            ]
        );
        let mut filtered = PaletteState::new();
        filtered.open();
        for (label, mode, _) in &choices {
            filtered.set_query(*label);
            assert_eq!(
                filtered.selected_action(),
                Some(PaletteAction::NewTabMode(*mode))
            );
        }
        let bindings = KeyBindings::default_bindings();
        assert_eq!(
            bindings.get_command("ctrl+shift+t"),
            Some(Command::SessionNew)
        );
        for default in TerminalMode::PRESENTATIONS {
            let config = crate::config::Config {
                terminal_mode: Some(default),
                active_tab_mode: Some(TerminalMode::Unified),
                ..Default::default()
            };
            let saved = toml::to_string(&config).unwrap();
            for (_, requested, id) in &choices {
                let command: Command = id.parse().unwrap();
                assert_eq!(command.new_tab_mode(), Some(*requested));
                assert_eq!(command.to_string(), *id);
                assert!(bindings.shortcut_label(id).is_none());
                let new_tab = config.for_new_tab(Some(*requested));
                assert_eq!(new_tab.effective_terminal_mode(), *requested);
                assert_eq!(new_tab.default_terminal_mode(), default);
                assert_eq!(config.effective_terminal_mode(), TerminalMode::Unified);
                assert_eq!(toml::to_string(&config).unwrap(), saved);
                assert_eq!(config.for_new_tab(None).effective_terminal_mode(), default);
            }
        }
    }
}
