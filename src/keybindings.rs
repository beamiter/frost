/// 快捷键可配置化系统
use crate::persistence::{self, FileRevision};
use jterm_core::keybindings::{parse, Chord, Mods, ParseError};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

const MAX_KEYBINDINGS_BYTES: u64 = 256 * 1024;

/// 所有可用的命令
// Variant names mirror their `Display` command ids verbatim, even where that
// ends in "...Command" (block:copy_command / block:recall_command).
#[allow(clippy::enum_variant_names)]
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Command {
    // === 会话管理 ===
    SessionNew,
    SessionNewShell,
    SessionNewBlock,
    SessionNewUnified,
    SessionNewChat,

    SessionClose,
    SessionNext,
    SessionPrev,
    SessionJump(usize), // 跳转到第 N 个会话 (0-8; defaults expose 0-7)
    SessionLast,
    SessionRecent,

    // === 编辑操作 ===
    EditCopy,
    QuickSelect,
    EditCopyBlockOutput,
    EditPaste,

    // === 搜索操作 ===
    SearchOpen,
    SearchClose,
    SearchNext,
    SearchPrev,
    SearchHistoryPrev,
    SearchHistoryNext,
    SearchReplaceToggle,

    // === 终端操作 ===
    TerminalSendSigint, // Ctrl+C
    TerminalSendEof,    // Ctrl+D
    TerminalClear,      // Ctrl+L
    TerminalScrollUp,
    TerminalScrollDown,
    TerminalPromptPrev,
    TerminalPromptNext,
    TerminalCopyLastOutput,

    // === 命令块（OSC 133 block mode）===
    // Mostly unbound by default: ctrl+shift+x (the anvil/4 chord for jump-
    // first-failed) already means pane:swap in this repo's defaults,
    // ctrl+alt+up/down (the natural select-prev/next chords) are
    // pane:focus_up/down here, and ctrl+alt+left/right (the natural
    // jump-prev/next-failed chords) are pane:focus_left/right. The P0 batch
    // actions keep the family chords (Ctrl+Shift+A/I/K), and block:search uses
    // Ctrl+Alt+F because Ctrl+Shift+G is terminal:copy_last_output here;
    // Bookmark toggling/navigation use the family Ctrl+Shift+B and Ctrl+,/.
    // chords. The failed-block Agent actions (fix/explain/retry) ride the same
    // free Ctrl+Alt letter family as block:search: Ctrl+Alt+X/E/T. The
    // remaining block commands stay palette-only until bound.
    BlockJumpFirstFailed,
    BlockJumpPrevFailed,
    BlockJumpNextFailed,
    BlockCopyCommand,
    BlockCopyOutput,
    BlockRecallCommand,
    BlockSelectAll,
    BlockClear,
    /// Restore the blocks removed by the most recent Clear Blocks. Like
    /// anvil/forge it ships palette-only (no default chord) but stays bindable.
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
    // Failed-block Agent/retry actions (f740a6f) ride the free Ctrl+Alt
    // letter family like block:search and search:replace:toggle.
    BlockFixWithAgent,
    BlockExplainWithAgent,
    BlockRetryFailed,
    /// Fold/unfold the selected block's output. Ctrl+Alt+Z keeps it in the
    /// same free Ctrl+Alt letter family as the other block chords.
    BlockToggleCollapse,
    BlockMenu,

    // === 分屏操作 ===
    TerminalSplitVertical,   // Ctrl+Shift+E (left/right)
    TerminalSplitHorizontal, // Ctrl+Shift+D (top/bottom)
    TerminalClosePane,       // Ctrl+Shift+W
    PaneFocusNext,
    PaneFocusPrev,
    PaneFocusLeft,
    PaneFocusRight,
    PaneFocusUp,
    PaneFocusDown,
    PaneResizeLeft,
    PaneResizeRight,
    PaneResizeUp,
    PaneResizeDown,
    PaneZoomToggle,
    PaneSwap,
    /// Reset every split divider in the focused tab to an even share. ember
    /// ships this palette-only too, so no default chord here.
    PaneEqualize,

    // === 窗口操作 ===
    WindowClose,

    // === 配置 ===
    ConfigOpen,
    ConfigClose,
    ConfigToggle,
    SidebarToggle,
    CopyDirectory,
    WallpaperToggle,
    WallpaperShow,
    WallpaperHide,
    WallpaperSet(crate::welcome_scene::WelcomeTheme),
    WallpaperMotion,
    WallpaperNext,
    WallpaperPrevious,

    AgentToggle,
    /// Show or hide the persistent AI chats library panel (anvil's
    /// `toggle_ai_panel` action and its Ctrl+Shift+Alt+A chord).
    ///
    /// The id is the family's `ai_chat:toggle` — singular, like the
    /// `agent:toggle` / `sidebar:toggle` / `debug:toggle` it sits beside. One
    /// id and one chord for one panel across anvil, forge, ember and frost:
    /// a per-app spelling makes a shared keybindings file mean different
    /// things in different windows.
    AiChatToggle,
    /// Open a coding-agent CLI in a new tab at the active pane cwd.
    AgentSessions,
    ShowCodexCli,
    /// Reveal the native Codex IDE without changing or closing the project.
    ShowCodexIde,
    /// Show or hide the experimental Tasks dock (the palette's "Toggle Tasks
    /// Dashboard"). Ctrl+Alt+Shift+T by default, the chord anvil and forge use
    /// for their Tasks panel; with the dashboard disabled it explains how to
    /// enable it instead.
    TaskToggle,
    AgentLaunchCodex,
    AgentResumeCodex,
    AgentLaunchAgy,
    AgentResumeAgy,
    AgentLaunchClaude,
    AgentLaunchOpenCode,
    AgentLaunchKimi,

    /// Explicit application-only greeting; deliberately has no default chord.
    OrganismHello,
    RemoteDesktop,

    // === 字体缩放 ===
    FontZoomIn,
    FontZoomOut,
    FontZoomReset,

    // === 窗口透明度 ===
    OpacityIncrease,
    OpacityDecrease,
}

impl std::fmt::Display for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Command::OrganismHello => write!(f, "organism:hello"),
            Command::RemoteDesktop => write!(f, "remote:desktop"),
            Command::SessionNew => write!(f, "session:new"),
            Command::SessionNewShell => write!(f, "session:new_shell"),
            Command::SessionNewBlock => write!(f, "session:new_block"),
            Command::SessionNewUnified => write!(f, "session:new_unified"),
            Command::SessionNewChat => write!(f, "session:new_chat"),
            Command::SessionClose => write!(f, "session:close"),
            Command::SessionNext => write!(f, "session:next"),
            Command::SessionPrev => write!(f, "session:prev"),
            Command::SessionJump(n) => write!(f, "session:jump:{}", n),
            Command::SessionLast => write!(f, "session:last"),
            Command::SessionRecent => write!(f, "session:recent"),
            Command::EditCopy => write!(f, "edit:copy"),
            Command::QuickSelect => write!(f, "edit:quick_select"),
            Command::EditCopyBlockOutput => write!(f, "edit:copy_block_output"),
            Command::EditPaste => write!(f, "edit:paste"),
            Command::SearchOpen => write!(f, "search:open"),
            Command::SearchClose => write!(f, "search:close"),
            Command::SearchNext => write!(f, "search:next"),
            Command::SearchPrev => write!(f, "search:prev"),
            Command::SearchHistoryPrev => write!(f, "search:history:prev"),
            Command::SearchHistoryNext => write!(f, "search:history:next"),
            Command::SearchReplaceToggle => write!(f, "search:replace:toggle"),
            Command::TerminalSendSigint => write!(f, "terminal:send_sigint"),
            Command::TerminalSendEof => write!(f, "terminal:send_eof"),
            Command::TerminalClear => write!(f, "terminal:clear"),
            Command::TerminalScrollUp => write!(f, "terminal:scroll_up"),
            Command::TerminalScrollDown => write!(f, "terminal:scroll_down"),
            Command::TerminalPromptPrev => write!(f, "terminal:prompt_prev"),
            Command::TerminalPromptNext => write!(f, "terminal:prompt_next"),
            Command::TerminalCopyLastOutput => write!(f, "terminal:copy_last_output"),
            Command::BlockJumpFirstFailed => write!(f, "block:jump_first_failed"),
            Command::BlockJumpPrevFailed => write!(f, "block:jump_prev_failed"),
            Command::BlockJumpNextFailed => write!(f, "block:jump_next_failed"),
            Command::BlockCopyCommand => write!(f, "block:copy_command"),
            Command::BlockCopyOutput => write!(f, "block:copy_output"),
            Command::BlockRecallCommand => write!(f, "block:recall_command"),
            Command::BlockSelectAll => write!(f, "block:select_all"),
            Command::BlockClear => write!(f, "block:clear"),
            Command::BlockUndoClear => write!(f, "block:undo_clear"),
            Command::BlockSelectPrev => write!(f, "block:select_prev"),
            Command::BlockSelectNext => write!(f, "block:select_next"),
            Command::BlockReinputSelectedCommands => {
                write!(f, "block:reinput_selected_commands")
            }
            Command::BlockCopyBlock => write!(f, "block:copy_block"),
            Command::BlockCopyMarkdown => write!(f, "block:copy_markdown"),
            Command::BlockExportSessionMarkdown => {
                write!(f, "block:export_session_markdown")
            }
            Command::BlockExportSessionJson => write!(f, "block:export_session_json"),
            Command::BlockCompareSelected => write!(f, "block:compare_selected"),
            Command::BlockComparePrevious => write!(f, "block:compare_previous"),
            Command::BlockExportSelectedMarkdown => write!(f, "block:export_selected_markdown"),
            Command::BlockExportSelectedJson => write!(f, "block:export_selected_json"),
            Command::BlockSearch => write!(f, "block:search"),
            Command::BlockToggleBookmark => write!(f, "block:toggle_bookmark"),
            Command::BlockJumpPrevBookmark => write!(f, "block:jump_prev_bookmark"),
            Command::BlockJumpNextBookmark => write!(f, "block:jump_next_bookmark"),
            Command::BlockFixWithAgent => write!(f, "block:fix_with_agent"),
            Command::BlockExplainWithAgent => write!(f, "block:explain_with_agent"),
            Command::BlockRetryFailed => write!(f, "block:retry_failed"),
            Command::BlockToggleCollapse => write!(f, "block:toggle_collapse"),
            Command::BlockMenu => write!(f, "block:menu"),
            Command::TerminalSplitVertical => write!(f, "terminal:split_vertical"),
            Command::TerminalSplitHorizontal => write!(f, "terminal:split_horizontal"),
            Command::TerminalClosePane => write!(f, "terminal:close_pane"),
            Command::PaneFocusNext => write!(f, "pane:focus_next"),
            Command::PaneFocusPrev => write!(f, "pane:focus_prev"),
            Command::PaneFocusLeft => write!(f, "pane:focus_left"),
            Command::PaneFocusRight => write!(f, "pane:focus_right"),
            Command::PaneFocusUp => write!(f, "pane:focus_up"),
            Command::PaneFocusDown => write!(f, "pane:focus_down"),
            Command::PaneResizeLeft => write!(f, "pane:resize_left"),
            Command::PaneResizeRight => write!(f, "pane:resize_right"),
            Command::PaneResizeUp => write!(f, "pane:resize_up"),
            Command::PaneResizeDown => write!(f, "pane:resize_down"),
            Command::PaneZoomToggle => write!(f, "pane:zoom_toggle"),
            Command::PaneSwap => write!(f, "pane:swap"),
            Command::PaneEqualize => write!(f, "pane:equalize"),
            Command::WindowClose => write!(f, "window:close"),
            Command::ConfigOpen => write!(f, "config:open"),
            Command::ConfigClose => write!(f, "config:close"),
            Command::ConfigToggle => write!(f, "config:toggle"),
            Command::SidebarToggle => write!(f, "sidebar:toggle"),
            Command::CopyDirectory => write!(f, "edit:copy_directory"),
            Command::WallpaperToggle => write!(f, "wallpaper:toggle"),
            Command::WallpaperShow => write!(f, "wallpaper:show"),
            Command::WallpaperHide => write!(f, "wallpaper:hide"),
            Command::WallpaperSet(theme) => write!(f, "{}", theme.command_id()),
            Command::WallpaperMotion => write!(f, "wallpaper:motion"),
            Command::WallpaperNext => write!(f, "wallpaper:next"),
            Command::WallpaperPrevious => write!(f, "wallpaper:previous"),

            Command::AgentToggle => write!(f, "agent:toggle"),
            Command::AiChatToggle => write!(f, "ai_chat:toggle"),
            Command::ShowCodexCli => write!(f, "agent_workspace:codex"),
            Command::ShowCodexIde => write!(f, "codex_ide:show"),
            Command::AgentSessions => write!(f, "agent:sessions"),
            Command::TaskToggle => write!(f, "task:toggle"),
            Command::AgentLaunchCodex => write!(f, "agent:launch:codex"),
            Command::AgentResumeCodex => write!(f, "agent:resume:codex"),
            Command::AgentLaunchAgy => write!(f, "agent:launch:agy"),
            Command::AgentResumeAgy => write!(f, "agent:resume:agy"),
            Command::AgentLaunchClaude => write!(f, "agent:launch:claude"),
            Command::AgentLaunchOpenCode => write!(f, "agent:launch:opencode"),
            Command::AgentLaunchKimi => write!(f, "agent:launch:kimi"),
            Command::FontZoomIn => write!(f, "font:zoom_in"),
            Command::FontZoomOut => write!(f, "font:zoom_out"),
            Command::FontZoomReset => write!(f, "font:zoom_reset"),
            Command::OpacityIncrease => write!(f, "opacity:increase"),
            Command::OpacityDecrease => write!(f, "opacity:decrease"),
        }
    }
}

impl std::str::FromStr for Command {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "organism:hello" => Ok(Command::OrganismHello),
            "remote:desktop" => Ok(Command::RemoteDesktop),
            "session:new" => Ok(Command::SessionNew),
            "session:new_shell" => Ok(Command::SessionNewShell),
            "session:new_block" => Ok(Command::SessionNewBlock),
            "session:new_unified" => Ok(Command::SessionNewUnified),
            "session:new_chat" => Ok(Command::SessionNewChat),
            "session:close" => Ok(Command::SessionClose),
            "session:next" => Ok(Command::SessionNext),
            "session:prev" => Ok(Command::SessionPrev),
            "session:last" => Ok(Command::SessionLast),
            "session:recent" => Ok(Command::SessionRecent),
            "edit:copy" => Ok(Command::EditCopy),
            "edit:quick_select" => Ok(Command::QuickSelect),
            "edit:copy_block_output" => Ok(Command::EditCopyBlockOutput),
            "edit:paste" => Ok(Command::EditPaste),
            "search:open" => Ok(Command::SearchOpen),
            "search:close" => Ok(Command::SearchClose),
            "search:next" => Ok(Command::SearchNext),
            "search:prev" => Ok(Command::SearchPrev),
            "search:history:prev" => Ok(Command::SearchHistoryPrev),
            "search:history:next" => Ok(Command::SearchHistoryNext),
            "search:replace:toggle" => Ok(Command::SearchReplaceToggle),
            "terminal:send_sigint" => Ok(Command::TerminalSendSigint),
            "terminal:send_eof" => Ok(Command::TerminalSendEof),
            "terminal:clear" => Ok(Command::TerminalClear),
            "terminal:scroll_up" => Ok(Command::TerminalScrollUp),
            "terminal:scroll_down" => Ok(Command::TerminalScrollDown),
            "terminal:prompt_prev" => Ok(Command::TerminalPromptPrev),
            "terminal:prompt_next" => Ok(Command::TerminalPromptNext),
            "terminal:copy_last_output" => Ok(Command::TerminalCopyLastOutput),
            "block:jump_first_failed" => Ok(Command::BlockJumpFirstFailed),
            "block:jump_prev_failed" => Ok(Command::BlockJumpPrevFailed),
            "block:jump_next_failed" => Ok(Command::BlockJumpNextFailed),
            "block:copy_command" => Ok(Command::BlockCopyCommand),
            "block:copy_output" => Ok(Command::BlockCopyOutput),
            "block:recall_command" => Ok(Command::BlockRecallCommand),
            "block:select_all" => Ok(Command::BlockSelectAll),
            "block:clear" => Ok(Command::BlockClear),
            "block:undo_clear" => Ok(Command::BlockUndoClear),
            "block:select_prev" => Ok(Command::BlockSelectPrev),
            "block:select_next" => Ok(Command::BlockSelectNext),
            "block:reinput_selected_commands" => Ok(Command::BlockReinputSelectedCommands),
            "block:copy_block" => Ok(Command::BlockCopyBlock),
            "block:copy_markdown" => Ok(Command::BlockCopyMarkdown),
            "block:export_session_markdown" => Ok(Command::BlockExportSessionMarkdown),
            "block:export_session_json" => Ok(Command::BlockExportSessionJson),
            "block:compare_selected" => Ok(Command::BlockCompareSelected),
            "block:compare_previous" => Ok(Command::BlockComparePrevious),
            "block:export_selected_markdown" => Ok(Command::BlockExportSelectedMarkdown),
            "block:export_selected_json" => Ok(Command::BlockExportSelectedJson),
            "block:search" => Ok(Command::BlockSearch),
            "block:toggle_bookmark" => Ok(Command::BlockToggleBookmark),
            "block:jump_prev_bookmark" => Ok(Command::BlockJumpPrevBookmark),
            "block:jump_next_bookmark" => Ok(Command::BlockJumpNextBookmark),
            "block:fix_with_agent" => Ok(Command::BlockFixWithAgent),
            "block:explain_with_agent" => Ok(Command::BlockExplainWithAgent),
            "block:retry_failed" => Ok(Command::BlockRetryFailed),
            "block:toggle_collapse" => Ok(Command::BlockToggleCollapse),
            "block:menu" => Ok(Command::BlockMenu),
            "terminal:split_vertical" => Ok(Command::TerminalSplitVertical),
            "terminal:split_horizontal" => Ok(Command::TerminalSplitHorizontal),
            "terminal:close_pane" => Ok(Command::TerminalClosePane),
            "pane:focus_next" => Ok(Command::PaneFocusNext),
            "pane:focus_prev" => Ok(Command::PaneFocusPrev),
            "pane:focus_left" => Ok(Command::PaneFocusLeft),
            "pane:focus_right" => Ok(Command::PaneFocusRight),
            "pane:focus_up" => Ok(Command::PaneFocusUp),
            "pane:focus_down" => Ok(Command::PaneFocusDown),
            "pane:resize_left" => Ok(Command::PaneResizeLeft),
            "pane:resize_right" => Ok(Command::PaneResizeRight),
            "pane:resize_up" => Ok(Command::PaneResizeUp),
            "pane:resize_down" => Ok(Command::PaneResizeDown),
            "pane:zoom_toggle" => Ok(Command::PaneZoomToggle),
            "pane:swap" => Ok(Command::PaneSwap),
            "pane:equalize" => Ok(Command::PaneEqualize),
            "window:close" => Ok(Command::WindowClose),
            "config:open" => Ok(Command::ConfigOpen),
            "config:close" => Ok(Command::ConfigClose),
            "config:toggle" => Ok(Command::ConfigToggle),
            "sidebar:toggle" => Ok(Command::SidebarToggle),
            "edit:copy_directory" => Ok(Command::CopyDirectory),
            "wallpaper:toggle" => Ok(Command::WallpaperToggle),
            "wallpaper:show" => Ok(Command::WallpaperShow),
            "wallpaper:hide" => Ok(Command::WallpaperHide),
            "wallpaper:motion" => Ok(Command::WallpaperMotion),
            "wallpaper:next" => Ok(Command::WallpaperNext),
            "wallpaper:previous" => Ok(Command::WallpaperPrevious),

            "agent:toggle" => Ok(Command::AgentToggle),
            "ai_chat:toggle" => Ok(Command::AiChatToggle),
            "agent:sessions" => Ok(Command::AgentSessions),
            "agent_workspace:codex" => Ok(Command::ShowCodexCli),
            "codex_ide:show" => Ok(Command::ShowCodexIde),
            "task:toggle" => Ok(Command::TaskToggle),
            "agent:launch:codex" => Ok(Command::AgentLaunchCodex),
            "agent:resume:codex" => Ok(Command::AgentResumeCodex),
            "agent:launch:agy" => Ok(Command::AgentLaunchAgy),
            "agent:resume:agy" => Ok(Command::AgentResumeAgy),
            "agent:launch:claude" => Ok(Command::AgentLaunchClaude),
            "agent:launch:opencode" => Ok(Command::AgentLaunchOpenCode),
            "agent:launch:kimi" => Ok(Command::AgentLaunchKimi),
            "font:zoom_in" => Ok(Command::FontZoomIn),
            "font:zoom_out" => Ok(Command::FontZoomOut),
            "font:zoom_reset" => Ok(Command::FontZoomReset),
            "opacity:increase" => Ok(Command::OpacityIncrease),
            "opacity:decrease" => Ok(Command::OpacityDecrease),
            s if s.starts_with("session:jump:") => {
                let num_str = &s[13..];
                let num = num_str
                    .parse::<usize>()
                    .map_err(|_| format!("Invalid session number: {}", num_str))?;
                if num < 9 {
                    Ok(Command::SessionJump(num))
                } else {
                    Err(format!("Session number out of range: {}", num))
                }
            }
            s if s.starts_with("wallpaper:") => crate::welcome_scene::WelcomeTheme::ALL
                .into_iter()
                .find(|theme| theme.command_id() == s)
                .map(Command::WallpaperSet)
                .ok_or_else(|| format!("Unknown wallpaper command: {s}")),
            _ => Err(format!("Unknown command: {}", s)),
        }
    }
}

/// 快捷键字符串归一化。chord 的解析/序列化本体在家族共享的
/// `jterm_core::keybindings`（anvil..4 共用一套语法）；这里只保留
/// frost 的入口名。
pub struct KeyBinding;

impl KeyBinding {
    /// Canonicalize a binding string to the `ctrl+shift+alt+super+key` order
    /// (all lowercase) used internally. Parsing is the family union grammar
    /// from `jterm_core::keybindings::parse`: any modifier order, modifier
    /// aliases (`control` -> ctrl, `option` -> alt, `cmd`/`command`/`win`/
    /// `meta` -> super), named-key aliases (`enter`/`return`, `esc`/`escape`,
    /// `arrowleft`/`left`, `page_up`/`prior`/`pageup`, ...), the plus-as-key
    /// forms (`ctrl++`, `ctrl+shift++`), `f1`..`f24`, and Unicode (not ASCII)
    /// lowercasing. `\` folds to the word `backslash` so stored strings never
    /// need TOML escaping. Returns `None` if the string isn't a valid binding
    /// — the per-entry diagnostics in
    /// [`KeyBindings::from_toml_with_diagnostics`] rely on that. This is what
    /// lets a user-written `shift+ctrl+f` or `cmd+c` actually match.
    pub fn canonical(binding_str: &str) -> Option<String> {
        jterm_core::keybindings::parse(binding_str)
            .ok()
            .map(|chord| chord.canonical())
    }
}

/// 快捷键绑定集合
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KeyBindings {
    #[serde(flatten)]
    pub bindings: HashMap<String, String>, // "ctrl+shift+a" => "command:name"
}

#[derive(Clone, Debug)]
pub struct KeyBindingsLoad {
    pub bindings: KeyBindings,
    pub diagnostics: Vec<String>,
    /// False when the file itself could not be read or parsed. Callers doing a
    /// live reload should retain their last-known-good table in that case.
    pub usable: bool,
    /// Exact observed contents. Parse failures carry a revision so the same
    /// bad bytes are diagnosed once; transient read failures leave this None
    /// and are retried on the next tick.
    pub revision: Option<FileRevision>,
}

const MAX_SHORTCUT_DISPLAY_BYTES: usize = 256;
const MAX_SHOWN_CHORDS: usize = 3;

/// A bare key ignores modifiers, a set of modifiers can be a subset, and
/// a complete chord must match exactly. Never combine two aliases of a row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ShortcutFilter {
    Bound,
    Unbound,
    Chord(Chord),
    Modifiers(Mods),
}

impl ShortcutFilter {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        if value.eq_ignore_ascii_case("bound") || value == "已绑定" {
            return Some(Self::Bound);
        }
        if value.eq_ignore_ascii_case("unbound") || value == "未绑定" {
            return Some(Self::Unbound);
        }
        let value = value.replace('＋', "+");
        match parse(&value) {
            Ok(chord) => Some(Self::Chord(chord)),
            // Core rejects modifiers without a key. Add a temporary key to
            // validate the entire set with the same aliases and duplicates
            // as keybindings.toml. An unfinished "ctrl+" stays invalid.
            Err(ParseError::MissingKey) if !value.ends_with('+') => parse(&format!("{value}+x"))
                .ok()
                .map(|chord| Self::Modifiers(chord.mods)),
            _ => None,
        }
    }

    fn matches(self, chord: Option<Chord>) -> bool {
        let Some(chord) = chord else {
            return self == Self::Unbound;
        };
        match self {
            Self::Bound => true,
            Self::Unbound => false,
            Self::Chord(want) => {
                want.key == chord.key && (want.mods == Mods::default() || want.mods == chord.mods)
            }
            Self::Modifiers(want) => {
                (!want.ctrl || chord.mods.ctrl)
                    && (!want.shift || chord.mods.shift)
                    && (!want.alt || chord.mods.alt)
                    && (!want.sup || chord.mods.sup)
            }
        }
    }
}

/// Each shortcut must satisfy the whole query on its own. An unbound row
/// participates once as None, never as the result of excluding its last key.
#[derive(Default)]
pub(crate) struct ShortcutFilters {
    pub required: Option<ShortcutFilter>,
    pub excluded: Vec<ShortcutFilter>,
}

impl ShortcutFilters {
    pub(crate) fn active(&self) -> bool {
        self.required.is_some() || !self.excluded.is_empty()
    }

    fn accepts(&self, chord: Option<Chord>) -> bool {
        self.required.is_none_or(|field| field.matches(chord))
            && !self.excluded.iter().any(|field| field.matches(chord))
    }

    pub(crate) fn matches_row(&self, chords: &[Chord]) -> bool {
        if chords.is_empty() {
            self.accepts(None)
        } else {
            chords.iter().any(|&chord| self.accepts(Some(chord)))
        }
    }

    pub(crate) fn label(&self, chords: &[Chord]) -> Option<String> {
        shortcut_display(
            chords
                .iter()
                .copied()
                .filter(|&chord| self.accepts(Some(chord))),
        )
    }
}

fn shortcut_display(chords: impl Iterator<Item = Chord>) -> Option<String> {
    let labels = displayed_chords(chords);
    (!labels.is_empty()).then(|| bound_shortcut_display(labels.join(" / ")))
}

fn displayed_chords(chords: impl Iterator<Item = Chord>) -> Vec<String> {
    chords
        .take(MAX_SHOWN_CHORDS)
        .map(|chord| chord.display())
        .collect()
}

pub(crate) fn bound_shortcut_display(text: impl Into<String>) -> String {
    jterm_core::review_input::safe_inline_display(&text.into(), MAX_SHORTCUT_DISPLAY_BYTES)
}

impl KeyBindings {
    pub fn new() -> Self {
        Self {
            bindings: HashMap::new(),
        }
    }

    /// 加载默认快捷键
    pub fn default_bindings() -> Self {
        let mut bindings = Self::new();

        // 会话管理
        bindings
            .bindings
            .insert("ctrl+shift+t".to_string(), "session:new".to_string());
        bindings
            .bindings
            .insert("ctrl+d".to_string(), "terminal:send_eof".to_string());
        bindings
            .bindings
            .insert("ctrl+tab".to_string(), "session:next".to_string());
        bindings
            .bindings
            .insert("ctrl+shift+tab".to_string(), "session:prev".to_string());
        bindings
            .bindings
            .insert("ctrl+pagedown".to_string(), "session:next".to_string());
        bindings
            .bindings
            .insert("ctrl+pageup".to_string(), "session:prev".to_string());

        // Browser-style tab switching: Ctrl+1..8 address the first eight tabs,
        // Ctrl+9 always selects the last tab, and Ctrl+0 resets the font size.
        for i in 0..8 {
            bindings
                .bindings
                .insert(format!("ctrl+{}", i + 1), format!("session:jump:{}", i));
        }
        bindings
            .bindings
            .insert("ctrl+9".to_string(), "session:last".to_string());
        bindings
            .bindings
            .insert("ctrl+alt+p".to_string(), "session:recent".to_string());

        // 编辑操作
        bindings
            .bindings
            .insert("ctrl+shift+c".to_string(), "edit:copy".to_string());
        bindings.bindings.insert(
            "ctrl+shift+space".to_string(),
            "edit:quick_select".to_string(),
        );
        bindings.bindings.insert(
            "ctrl+shift+alt+c".to_string(),
            "edit:copy_block_output".to_string(),
        );
        bindings
            .bindings
            .insert("ctrl+shift+v".to_string(), "edit:paste".to_string());
        bindings
            .bindings
            .insert("shift+insert".to_string(), "edit:paste".to_string());

        // 分屏操作
        bindings.bindings.insert(
            "ctrl+shift+e".to_string(),
            "terminal:split_vertical".to_string(),
        );
        bindings.bindings.insert(
            "ctrl+shift+d".to_string(),
            "terminal:split_horizontal".to_string(),
        );
        bindings.bindings.insert(
            "ctrl+shift+w".to_string(),
            "terminal:close_pane".to_string(),
        );
        for (key, command) in [
            ("left", "pane:focus_left"),
            ("right", "pane:focus_right"),
            ("up", "pane:focus_up"),
            ("down", "pane:focus_down"),
        ] {
            bindings
                .bindings
                .insert(format!("ctrl+alt+{key}"), command.to_string());
        }
        for (key, command) in [
            ("left", "pane:resize_left"),
            ("right", "pane:resize_right"),
            ("up", "pane:resize_up"),
            ("down", "pane:resize_down"),
        ] {
            bindings
                .bindings
                .insert(format!("ctrl+shift+alt+{key}"), command.to_string());
        }
        bindings
            .bindings
            .insert("ctrl+shift+z".to_string(), "pane:zoom_toggle".to_string());
        bindings
            .bindings
            .insert("ctrl+shift+x".to_string(), "pane:swap".to_string());

        // 搜索操作
        bindings
            .bindings
            .insert("ctrl+shift+f".to_string(), "search:open".to_string());
        // Same chord as ember's Find & Replace panel; Ctrl+Alt is otherwise
        // only used for pane focus (arrow keys), so the letter chord is free.
        bindings.bindings.insert(
            "ctrl+alt+r".to_string(),
            "search:replace:toggle".to_string(),
        );
        // Cross-block search picker. ctrl+shift+g (ember's chord) is
        // terminal:copy_last_output in this repo, so the free ctrl+alt letter
        // family carries it instead (like ctrl+alt+r above).
        bindings
            .bindings
            .insert("ctrl+alt+f".to_string(), "block:search".to_string());
        bindings
            .bindings
            .insert("ctrl+shift+a".to_string(), "block:select_all".to_string());
        bindings
            .bindings
            .insert("ctrl+shift+k".to_string(), "block:clear".to_string());
        bindings.bindings.insert(
            "ctrl+shift+i".to_string(),
            "block:reinput_selected_commands".to_string(),
        );
        bindings.bindings.insert(
            "ctrl+shift+b".to_string(),
            "block:toggle_bookmark".to_string(),
        );
        bindings
            .bindings
            .insert("ctrl+,".to_string(), "block:jump_prev_bookmark".to_string());
        bindings
            .bindings
            .insert("ctrl+.".to_string(), "block:jump_next_bookmark".to_string());
        // Failed-block Agent actions and retry: same free ctrl+alt letter
        // family as block:search (F) and search:replace:toggle (R). X/E/T do
        // not collide with any default (ctrl+alt letters in use: F/G/R) and
        // their alt-less bases (ctrl+x/e/t) are unbound, so the Alt-copy
        // fallback never shadows them.
        bindings
            .bindings
            .insert("ctrl+alt+x".to_string(), "block:fix_with_agent".to_string());
        bindings.bindings.insert(
            "ctrl+alt+e".to_string(),
            "block:explain_with_agent".to_string(),
        );
        bindings
            .bindings
            .insert("ctrl+alt+t".to_string(), "block:retry_failed".to_string());
        // Collapse/expand was right-click-only; Z is the remaining free letter
        // in this family (ctrl+shift+z is pane zoom, ctrl+z is unbound).
        bindings.bindings.insert(
            "ctrl+alt+z".to_string(),
            "block:toggle_collapse".to_string(),
        );

        // Selected-block scope only; inactive guards let the chord reach the PTY.
        bindings
            .bindings
            .insert("shift+f10".to_string(), "block:menu".to_string());

        // 配置操作
        bindings
            .bindings
            .insert("ctrl+shift+o".to_string(), "config:toggle".to_string());
        bindings
            .bindings
            .insert("ctrl+backslash".to_string(), "sidebar:toggle".to_string());
        bindings
            .bindings
            .insert("ctrl+alt+g".to_string(), "agent:toggle".to_string());
        // The family's AI-panel chord (Ctrl+Shift+Alt+A in display order),
        // stored in the shared canonical spelling. The ctrl+shift+alt trio is
        // otherwise used only by pane-resize arrows and copy-block-output, so
        // the letter is free.
        bindings
            .bindings
            .insert("ctrl+shift+alt+a".to_string(), "ai_chat:toggle".to_string());

        bindings
            .bindings
            .insert("ctrl+shift+alt+g".to_string(), "agent:sessions".to_string());
        // The Tasks dock, on anvil/forge's Ctrl+Alt+Shift+T. The letter is free
        // in the ctrl+shift+alt trio; its Alt-less base (session:new) is not
        // edit:copy, so the Alt-copy fallback cannot shadow it.
        bindings
            .bindings
            .insert("ctrl+shift+alt+t".to_string(), "task:toggle".to_string());

        // 终端操作
        bindings
            .bindings
            .insert("ctrl+up".to_string(), "terminal:scroll_up".to_string());
        bindings
            .bindings
            .insert("ctrl+down".to_string(), "terminal:scroll_down".to_string());
        bindings.bindings.insert(
            "ctrl+shift+up".to_string(),
            "terminal:prompt_prev".to_string(),
        );
        bindings.bindings.insert(
            "ctrl+shift+down".to_string(),
            "terminal:prompt_next".to_string(),
        );
        bindings.bindings.insert(
            "ctrl+shift+g".to_string(),
            "terminal:copy_last_output".to_string(),
        );

        // 字体缩放
        bindings
            .bindings
            .insert("ctrl+=".to_string(), "font:zoom_in".to_string());
        bindings
            .bindings
            .insert("ctrl+-".to_string(), "font:zoom_out".to_string());
        bindings
            .bindings
            .insert("ctrl+0".to_string(), "font:zoom_reset".to_string());

        // 窗口透明度实时调节，与 anvil/forge 相同的键位。
        bindings
            .bindings
            .insert("ctrl+alt+=".to_string(), "opacity:increase".to_string());
        bindings
            .bindings
            .insert("ctrl+alt+-".to_string(), "opacity:decrease".to_string());

        bindings
    }

    /// The chords currently bound to one command id, in display form.
    ///
    /// This is the reverse of [`Self::get_command`] and exists because the
    /// command palette and the Keyboard Shortcuts panel used to print
    /// hardcoded chords: they showed frost's shipped defaults regardless of
    /// what the user had actually bound, so the two surfaces whose entire job
    /// is to teach the keyboard were the two that could be wrong. A user who
    /// rebound `edit:copy`, or unbound it, was told the opposite.
    ///
    /// Sorted by the stored canonical spelling so the rendering is stable
    /// across runs (the table is a `HashMap`), and capped: a command with more
    /// aliases than this has a legible label instead of a row that grows
    /// without bound.
    pub fn chords_for(&self, command_id: &str) -> Vec<String> {
        displayed_chords(self.all_chords_for(command_id))
    }

    /// The palette indexes every alias before applying the display cap.
    pub(crate) fn all_chords_for(&self, command_id: &str) -> impl Iterator<Item = Chord> + '_ {
        let mut bound: Vec<&String> = self
            .bindings
            .iter()
            .filter(|(_, bound_id)| bound_id.as_str() == command_id)
            .map(|(chord, _)| chord)
            .collect();
        bound.sort_unstable();
        bound.into_iter().filter_map(|chord| parse(chord).ok())
    }

    /// One display label for a command id, or `None` when nothing is bound.
    ///
    /// An unbound command deliberately has no label rather than falling back
    /// to the shipped default: the default is exactly the wrong answer for a
    /// user who removed the binding.
    pub fn shortcut_label(&self, command_id: &str) -> Option<String> {
        shortcut_display(self.all_chords_for(command_id))
    }

    /// 获取快捷键对应的命令
    pub fn get_command(&self, key_str: &str) -> Option<Command> {
        let normalized = KeyBinding::canonical(key_str)?;
        self.bindings
            .get(&normalized)
            .and_then(|cmd_str| cmd_str.parse::<Command>().ok())
    }

    /// 检测快捷键冲突
    #[cfg(test)]
    pub fn check_conflicts(&self) -> Vec<String> {
        let mut conflicts = Vec::new();

        // 如果两个不同的快捷键映射到同一个命令，不算冲突
        // 如果一个快捷键映射到多个命令，这在 HashMap 中不会发生

        for (binding, command_str) in &self.bindings {
            if let Err(e) = command_str.parse::<Command>() {
                conflicts.push(format!("Invalid command in binding '{}': {}", binding, e));
            }
        }

        conflicts
    }

    /// Merge user TOML over defaults while retaining every valid entry. Invalid
    /// bindings are diagnosed individually instead of discarding the entire
    /// custom table. Shared unbind tokens remove a chord. Conflicting aliases
    /// of one chord retain its default (or leave it unbound when no default
    /// exists), rather than choosing a command in random HashMap order.
    pub fn from_toml_with_diagnostics(content: &str) -> Result<KeyBindingsLoad, toml::de::Error> {
        let mut bindings = Self::default_bindings();
        let mut diagnostics = Vec::new();
        let user_bindings: KeyBindings = toml::from_str(content)?;
        let mut entries: Vec<_> = user_bindings.bindings.into_iter().collect();
        entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let mut parsed: HashMap<String, (String, Option<String>, bool)> = HashMap::new();
        for (key, value) in entries {
            let Some(canonical) = KeyBinding::canonical(&key) else {
                diagnostics.push(format!("Invalid shortcut \"{key}\""));
                continue;
            };
            let command = if jterm_core::keybindings::is_unbind_token(&value) {
                None
            } else {
                match value.parse::<Command>() {
                    Ok(command) => Some(command.to_string()),
                    Err(error) => {
                        diagnostics.push(format!("Invalid command for \"{key}\": {error}"));
                        continue;
                    }
                }
            };
            if let Some((previous_key, previous_command, conflicted)) = parsed.get_mut(&canonical) {
                if *previous_command != command {
                    *conflicted = true;
                    diagnostics.push(format!(
                        "Conflicting shortcuts \"{previous_key}\" and \"{key}\" normalize to \"{canonical}\"; keeping its default binding"
                    ));
                }
            } else {
                parsed.insert(canonical, (key, command, false));
            }
        }
        for (canonical, (_, command, conflicted)) in parsed {
            if conflicted {
                continue;
            }
            match command {
                Some(command) => {
                    bindings.bindings.insert(canonical, command);
                }
                None => {
                    bindings.bindings.remove(&canonical);
                }
            }
        }
        Ok(KeyBindingsLoad {
            bindings,
            diagnostics,
            usable: true,
            revision: None,
        })
    }

    /// Load the user file with path-rich, UI-ready diagnostics.
    pub fn load_with_diagnostics() -> KeyBindingsLoad {
        let path = match Self::config_path() {
            Ok(path) => path,
            Err(error) => {
                let mut fallback = Self::fallback_load();
                fallback
                    .diagnostics
                    .push(format!("Cannot locate keybindings config: {error}"));
                fallback.usable = false;
                return fallback;
            }
        };
        Self::load_path_with_diagnostics(&path)
    }

    fn fallback_load() -> KeyBindingsLoad {
        KeyBindingsLoad {
            bindings: Self::default_bindings(),
            diagnostics: Vec::new(),
            usable: true,
            revision: None,
        }
    }

    fn load_path_with_diagnostics(path: &std::path::Path) -> KeyBindingsLoad {
        let mut fallback = Self::fallback_load();
        let revision = match persistence::read_revision(path, MAX_KEYBINDINGS_BYTES) {
            Ok(revision) => revision,
            Err(error) => {
                fallback
                    .diagnostics
                    .push(format!("Cannot read {}: {error}", path.display()));
                fallback.usable = false;
                return fallback;
            }
        };
        if revision == FileRevision::Missing {
            fallback.revision = Some(revision);
            return fallback;
        }
        let content = match revision
            .bytes()
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
        {
            Some(content) => content,
            None => {
                fallback.diagnostics.push(format!(
                    "Cannot parse {}: file is not valid UTF-8",
                    path.display()
                ));
                fallback.usable = false;
                fallback.revision = Some(revision);
                return fallback;
            }
        };
        match Self::from_toml_with_diagnostics(content) {
            Ok(mut loaded) => {
                for diagnostic in &mut loaded.diagnostics {
                    *diagnostic = format!("{}: {diagnostic}", path.display());
                }
                loaded.revision = Some(revision);
                loaded
            }
            Err(error) => {
                fallback
                    .diagnostics
                    .push(format!("Cannot parse {}: {error}", path.display()));
                fallback.usable = false;
                fallback.revision = Some(revision);
                fallback
            }
        }
    }

    /// 获取配置文件路径
    pub fn config_path() -> Result<PathBuf, Box<dyn std::error::Error>> {
        let config_dir = dirs::config_dir().ok_or("Could not determine config directory")?;
        Ok(config_dir.join("frost/keybindings.toml"))
    }

    pub fn config_revision() -> Result<FileRevision, String> {
        let path = Self::config_path().map_err(|error| error.to_string())?;
        persistence::read_revision(&path, MAX_KEYBINDINGS_BYTES)
            .map_err(|error| format!("Cannot read {}: {error}", path.display()))
    }
}

impl Default for KeyBindings {
    fn default() -> Self {
        Self::default_bindings()
    }
}

impl Command {
    pub(crate) fn new_tab_mode(&self) -> Option<crate::config::TerminalMode> {
        use crate::config::TerminalMode;
        match self {
            Self::SessionNewShell => Some(TerminalMode::Shell),
            Self::SessionNewBlock => Some(TerminalMode::Block),
            Self::SessionNewUnified => Some(TerminalMode::Unified),
            Self::SessionNewChat => Some(TerminalMode::Chat),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallpaper_scene_bindings_round_trip_only_canonical_ids() {
        for theme in crate::welcome_scene::WelcomeTheme::ALL {
            let command = Command::WallpaperSet(theme);
            assert_eq!(command.to_string(), theme.command_id());
            assert_eq!(theme.command_id().parse::<Command>().unwrap(), command);
        }
        for bad in [
            "wallpaper:unknown",
            "wallpaper:AURORA",
            "wallpaper:极光",
            "wallpaper: aurora",
            "wallpaper:aurora extra",
        ] {
            assert!(bad.parse::<Command>().is_err(), "{bad}");
        }
        assert_eq!(
            "wallpaper:show".parse::<Command>().unwrap(),
            Command::WallpaperShow
        );
        assert_eq!(
            "wallpaper:hide".parse::<Command>().unwrap(),
            Command::WallpaperHide
        );
    }

    #[test]
    fn workspace_productivity_commands_are_opt_in_bindings() {
        let defaults = KeyBindings::default_bindings();
        for (id, expected) in [
            ("edit:copy_directory", Command::CopyDirectory),
            ("wallpaper:toggle", Command::WallpaperToggle),
            ("wallpaper:show", Command::WallpaperShow),
            ("wallpaper:hide", Command::WallpaperHide),
            ("wallpaper:motion", Command::WallpaperMotion),
            ("wallpaper:next", Command::WallpaperNext),
            ("wallpaper:previous", Command::WallpaperPrevious),
        ] {
            assert_eq!(id.parse::<Command>().unwrap(), expected);
            assert_eq!(expected.to_string(), id);
            assert!(defaults.shortcut_label(id).is_none());
        }
    }

    #[test]
    fn quick_select_uses_the_family_chord_and_round_trips() {
        let map = KeyBindings::default_bindings();
        assert_eq!(
            map.get_command("ctrl+shift+space"),
            Some(Command::QuickSelect)
        );
        assert_eq!(map.get_command("ctrl+space"), None);
        assert_eq!(Command::QuickSelect.to_string(), "edit:quick_select");
        assert_eq!(
            "edit:quick_select".parse::<Command>().unwrap(),
            Command::QuickSelect
        );
    }
    use jterm_core::keybindings::{CommonAction, DEFAULT_CHORDS};

    fn write_private(path: &std::path::Path, contents: impl AsRef<[u8]>) {
        std::fs::write(path, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    struct ScratchDir(std::path::PathBuf);

    impl ScratchDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "frost-keybindings-{label}-{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn organism_hello_is_bindable_but_never_shipped_on_a_default_chord() {
        assert_eq!(
            "organism:hello".parse::<Command>(),
            Ok(Command::OrganismHello)
        );
        assert_eq!(Command::OrganismHello.to_string(), "organism:hello");
        let defaults = KeyBindings::default_bindings();
        assert!(defaults.chords_for("organism:hello").is_empty());
        let loaded =
            KeyBindings::from_toml_with_diagnostics("\"F8\" = \"organism:hello\"\n").unwrap();
        assert!(loaded.diagnostics.is_empty());
        assert_eq!(
            loaded.bindings.get_command("f8"),
            Some(Command::OrganismHello)
        );
        assert_eq!(
            loaded.bindings.shortcut_label("organism:hello").as_deref(),
            Some("F8")
        );
        let modified_chord =
            KeyBindings::from_toml_with_diagnostics("\"ctrl+h\" = \"organism:hello\"\n").unwrap();
        assert!(modified_chord.diagnostics.is_empty());
        assert_eq!(
            modified_chord.bindings.get_command("ctrl+h"),
            Some(Command::OrganismHello)
        );
    }

    #[test]
    fn test_command_parse() {
        let cmd: Command = "agent_workspace:codex".parse().unwrap();
        assert_eq!(cmd, Command::ShowCodexCli);
        assert_eq!(cmd.to_string(), "agent_workspace:codex");
        let cmd: Command = "codex_ide:show".parse().unwrap();
        assert_eq!(cmd, Command::ShowCodexIde);
        assert_eq!(cmd.to_string(), "codex_ide:show");

        let cmd: Command = "session:new".parse().unwrap();
        assert_eq!(cmd, Command::SessionNew);

        let cmd: Command = "session:jump:5".parse().unwrap();
        assert_eq!(cmd, Command::SessionJump(5));

        let cmd: Command = "sidebar:toggle".parse().unwrap();
        assert_eq!(cmd, Command::SidebarToggle);

        let cmd: Command = "pane:equalize".parse().unwrap();
        assert_eq!(cmd, Command::PaneEqualize);
        assert_eq!(cmd.to_string(), "pane:equalize");

        let cmd: Command = "edit:copy_block_output".parse().unwrap();
        assert_eq!(cmd, Command::EditCopyBlockOutput);
        assert_eq!(cmd.to_string(), "edit:copy_block_output");

        // The family id for this panel is singular, matching agent:toggle.
        let cmd: Command = "ai_chat:toggle".parse().unwrap();
        assert_eq!(cmd, Command::AiChatToggle);
        assert_eq!(cmd.to_string(), "ai_chat:toggle");
        assert!("ai_chats:toggle".parse::<Command>().is_err());

        let cmd: Command = "task:toggle".parse().unwrap();
        assert_eq!(cmd, Command::TaskToggle);
        assert_eq!(cmd.to_string(), "task:toggle");
    }

    /// The Tasks dock toggle ships on anvil/forge's chord without displacing
    /// any existing default.
    #[test]
    fn task_toggle_ships_on_the_family_chord_without_conflicts() {
        let defaults = KeyBindings::default_bindings();
        let chord = KeyBinding::canonical("ctrl+alt+shift+t").unwrap();
        // The table stores canonical keys, so one stored spelling means no
        // other default resolves this chord.
        let spellings = defaults
            .bindings
            .keys()
            .filter(|key| KeyBinding::canonical(key).as_deref() == Some(chord.as_str()))
            .count();
        assert_eq!(spellings, 1);
        // A second insert of the same key would silently replace an earlier
        // default: the chord is inserted exactly once, so it was unbound.
        let source = include_str!("keybindings.rs");
        let defaults_body = source
            .split("    pub fn default_bindings() -> Self {")
            .nth(1)
            .unwrap()
            .split("\n    }\n")
            .next()
            .unwrap();
        assert_eq!(
            defaults_body
                .matches(&format!(".insert(\"{chord}\".to_string()"))
                .count(),
            1,
            "the chord was previously unbound"
        );
        for chord in ["ctrl+alt+shift+t", "shift+alt+ctrl+T"] {
            assert_eq!(
                defaults.get_command(chord),
                Some(Command::TaskToggle),
                "{chord}"
            );
        }
        assert_eq!(defaults.chords_for("task:toggle").len(), 1);
        assert_eq!(
            defaults.get_command("ctrl+shift+t"),
            Some(Command::SessionNew),
            "the Alt-less base keeps its own command"
        );
    }

    #[test]
    fn shortcut_search_uses_the_binding_grammar_and_one_chord_at_a_time() {
        let chords = [
            "ctrl+a",
            "alt+b",
            "super+ctrl+alt+shift+left",
            "shift++",
            "ctrl+ю",
        ]
        .map(|s| parse(s).unwrap());
        let required = |value| ShortcutFilters {
            required: Some(ShortcutFilter::parse(value).unwrap()),
            ..Default::default()
        };
        for (value, label) in [
            ("Control", "Ctrl+A / Ctrl+Shift+Alt+Super+Left / Ctrl+Ю"),
            ("A", "Ctrl+A"),
            ("option+WIN", "Ctrl+Shift+Alt+Super+Left"),
            (
                "meta＋shift＋control＋alt＋arrowleft",
                "Ctrl+Shift+Alt+Super+Left",
            ),
            ("cmd+SHIFT", "Ctrl+Shift+Alt+Super+Left"),
            ("plus", "Shift++"),
            ("shift++", "Shift++"),
            ("ctrl+Ю", "Ctrl+Ю"),
        ] {
            let filter = required(value);
            assert!(filter.matches_row(&chords), "{value}");
            assert_eq!(filter.label(&chords).as_deref(), Some(label), "{value}");
        }
        for value in ["ctrl+left", "ctrl+b", "shift+a", "ctrl+alt+a"] {
            let filter = required(value);
            assert!(!filter.matches_row(&chords), "{value}");
            assert_eq!(filter.label(&chords), None);
        }
        assert!(!required("ctrl+alt").matches_row(&chords[..2]));
        for value in [
            "",
            "ctrl+",
            "ctrl++x",
            "ctrl+control",
            "alt+option+b",
            "ctrl+f25",
            "none+",
        ] {
            assert_eq!(ShortcutFilter::parse(value), None, "{value}");
        }
    }

    #[test]
    fn canonical_accepts_the_family_union_grammar() {
        // Reordering and aliases collapse to the one stored spelling.
        for (input, want) in [
            ("shift+ctrl+f", "ctrl+shift+f"),
            ("Control+Shift+T", "ctrl+shift+t"),
            ("cmd+c", "super+c"),
            ("option+left", "alt+left"),
            ("ctrl+enter", "ctrl+return"),
            ("ctrl+esc", "ctrl+escape"),
            ("ctrl+alt+arrowleft", "ctrl+alt+left"),
            ("ctrl+page_up", "ctrl+pageup"),
            ("ctrl+\\", "ctrl+backslash"),
            // Plus-as-key: frost alone used to reject these; the family
            // grammar accepts them (canonical form keeps the literal '+').
            ("ctrl++", "ctrl++"),
            ("ctrl+shift++", "ctrl+shift++"),
            ("ctrl+plus", "ctrl++"),
            // Unicode (not ASCII) lowercasing — same fold as the runtime
            // key mapper in main.rs.
            ("ctrl+Ю", "ctrl+ю"),
        ] {
            assert_eq!(
                KeyBinding::canonical(input).as_deref(),
                Some(want),
                "{input}"
            );
        }
        // Still invalid: empties, duplicate modifiers, and a doubled
        // separator mid-chord ("ctrl++x" is an empty modifier, not a key).
        for input in ["", "  ", "ctrl", "ctrl+shift", "ctrl+ctrl+t", "ctrl++x"] {
            assert_eq!(KeyBinding::canonical(input), None, "{input:?}");
        }
    }

    /// frost's command for each family-contract action. `None` rows are
    /// handled by the fixed app-chrome layer (`chrome_shortcut` in main.rs)
    /// rather than the configurable map.
    fn common_action_command(action: CommonAction) -> Option<Command> {
        use CommonAction as A;
        Some(match action {
            A::NewTab => Command::SessionNew,
            A::ClosePaneOrTab => Command::TerminalClosePane,
            A::Copy => Command::EditCopy,
            A::Paste => Command::EditPaste,
            A::NextTab | A::NextTabPage => Command::SessionNext,
            A::PrevTab | A::PrevTabPage => Command::SessionPrev,
            A::QuickSwitch(n) => Command::SessionJump(usize::from(n) - 1),
            A::LastTab => Command::SessionLast,
            A::FontIncrease => Command::FontZoomIn,
            A::FontDecrease => Command::FontZoomOut,
            A::FontReset => Command::FontZoomReset,
            A::Search => Command::SearchOpen,
            A::Settings => Command::ConfigToggle,
            A::Sidebar => Command::SidebarToggle,
            A::ScrollUp => Command::TerminalScrollUp,
            A::ScrollDown => Command::TerminalScrollDown,
            A::PaneFocusLeft => Command::PaneFocusLeft,
            A::PaneFocusRight => Command::PaneFocusRight,
            A::PaneFocusUp => Command::PaneFocusUp,
            A::PaneFocusDown => Command::PaneFocusDown,
            A::PaneResizeLeft => Command::PaneResizeLeft,
            A::PaneResizeRight => Command::PaneResizeRight,
            A::PaneResizeUp => Command::PaneResizeUp,
            A::PaneResizeDown => Command::PaneResizeDown,
            A::SplitSideBySide => Command::TerminalSplitVertical,
            A::SplitStacked => Command::TerminalSplitHorizontal,
            A::PaneZoom => Command::PaneZoomToggle,
            A::CommandPalette | A::DebugPanel => return None,
        })
    }

    /// The family ergonomic contract, driven by core's table so frost can't
    /// silently drift from anvil/2/4: every `DEFAULT_CHORDS` row is either
    /// bound to the mapped command or deliberately owned by the chrome layer
    /// (in which case the configurable map must leave the chord free).
    #[test]
    fn common_default_chord_matrix() {
        let bindings = KeyBindings::default_bindings();
        assert_eq!(
            bindings.get_command("shift+insert"),
            Some(Command::EditPaste)
        );
        for (action, chord) in DEFAULT_CHORDS {
            match common_action_command(*action) {
                Some(expected) => assert_eq!(
                    bindings.get_command(chord),
                    Some(expected),
                    "{action:?} ({chord})"
                ),
                None => assert_eq!(
                    bindings.get_command(chord),
                    None,
                    "{action:?} ({chord}) belongs to the chrome layer; a map \
                     binding would shadow it"
                ),
            }
        }
    }

    #[test]
    fn frost_chords_beyond_the_family_contract() {
        let bindings = KeyBindings::default_bindings();
        let cases = [
            ("ctrl+alt+p", Command::SessionRecent),
            ("ctrl+alt+shift+c", Command::EditCopyBlockOutput),
            ("ctrl+shift+a", Command::BlockSelectAll),
            ("ctrl+shift+k", Command::BlockClear),
            ("ctrl+shift+i", Command::BlockReinputSelectedCommands),
            ("ctrl+alt+g", Command::AgentToggle),
            ("ctrl+shift+alt+a", Command::AiChatToggle),
            ("ctrl+alt+shift+t", Command::TaskToggle),
            ("ctrl+alt+r", Command::SearchReplaceToggle),
            ("ctrl+shift+x", Command::PaneSwap),
            ("ctrl+d", Command::TerminalSendEof),
            ("ctrl+shift+up", Command::TerminalPromptPrev),
            ("ctrl+shift+down", Command::TerminalPromptNext),
            ("ctrl+shift+g", Command::TerminalCopyLastOutput),
            ("ctrl+,", Command::BlockJumpPrevBookmark),
            ("ctrl+.", Command::BlockJumpNextBookmark),
            ("ctrl+alt+x", Command::BlockFixWithAgent),
            ("ctrl+alt+e", Command::BlockExplainWithAgent),
            ("ctrl+alt+t", Command::BlockRetryFailed),
            ("ctrl+alt+z", Command::BlockToggleCollapse),
        ];
        for (chord, expected) in cases {
            assert_eq!(bindings.get_command(chord), Some(expected), "{chord}");
        }

        assert_eq!(
            bindings.get_command("ctrl+\\"),
            Some(Command::SidebarToggle),
            "literal and named backslash forms must canonicalize identically"
        );
        assert_eq!(bindings.get_command("ctrl+shift+j"), None);
    }

    #[test]
    fn block_commands_parse_and_p0_batch_actions_ship_bound() {
        for (name, expected) in [
            ("block:jump_first_failed", Command::BlockJumpFirstFailed),
            ("block:jump_prev_failed", Command::BlockJumpPrevFailed),
            ("block:jump_next_failed", Command::BlockJumpNextFailed),
            ("block:copy_command", Command::BlockCopyCommand),
            ("block:copy_output", Command::BlockCopyOutput),
            ("block:recall_command", Command::BlockRecallCommand),
            ("block:select_all", Command::BlockSelectAll),
            ("block:clear", Command::BlockClear),
            ("block:undo_clear", Command::BlockUndoClear),
            ("block:select_prev", Command::BlockSelectPrev),
            ("block:select_next", Command::BlockSelectNext),
            (
                "block:reinput_selected_commands",
                Command::BlockReinputSelectedCommands,
            ),
            ("block:copy_block", Command::BlockCopyBlock),
            ("block:copy_markdown", Command::BlockCopyMarkdown),
            (
                "block:export_session_markdown",
                Command::BlockExportSessionMarkdown,
            ),
            ("block:export_session_json", Command::BlockExportSessionJson),
            ("block:compare_selected", Command::BlockCompareSelected),
            ("block:compare_previous", Command::BlockComparePrevious),
            ("block:search", Command::BlockSearch),
            ("block:toggle_bookmark", Command::BlockToggleBookmark),
            ("block:jump_prev_bookmark", Command::BlockJumpPrevBookmark),
            ("block:jump_next_bookmark", Command::BlockJumpNextBookmark),
            ("block:fix_with_agent", Command::BlockFixWithAgent),
            ("block:explain_with_agent", Command::BlockExplainWithAgent),
            ("block:retry_failed", Command::BlockRetryFailed),
            ("block:toggle_collapse", Command::BlockToggleCollapse),
            ("block:menu", Command::BlockMenu),
        ] {
            assert_eq!(name.parse::<Command>().as_ref(), Ok(&expected), "{name}");
            assert_eq!(expected.to_string(), name);
        }
        // anvil/4 bind jump-first-failed to ctrl+shift+x, but that chord is
        // pane:swap here; ctrl+alt+up/down (select-prev/next elsewhere) and
        // ctrl+alt+left/right (the natural jump-prev/next-failed chords) are
        // pane focus here — so those block commands have no default chord.
        let bindings = KeyBindings::default_bindings();
        assert_eq!(
            bindings.get_command("ctrl+shift+x"),
            Some(Command::PaneSwap)
        );
        assert_eq!(
            bindings.get_command("ctrl+alt+up"),
            Some(Command::PaneFocusUp)
        );
        assert_eq!(
            bindings.get_command("ctrl+alt+down"),
            Some(Command::PaneFocusDown)
        );
        assert_eq!(
            bindings.get_command("ctrl+alt+left"),
            Some(Command::PaneFocusLeft)
        );
        assert_eq!(
            bindings.get_command("ctrl+alt+right"),
            Some(Command::PaneFocusRight)
        );
        // Search keeps frost's free ctrl+alt chord; the P0 batch actions use
        // the same family chords as anvil/forge.
        assert_eq!(
            bindings.get_command("ctrl+alt+f"),
            Some(Command::BlockSearch)
        );
        assert_eq!(
            bindings.get_command("ctrl+shift+a"),
            Some(Command::BlockSelectAll)
        );
        assert_eq!(
            bindings.get_command("ctrl+shift+i"),
            Some(Command::BlockReinputSelectedCommands)
        );
        assert_eq!(
            bindings.get_command("ctrl+shift+k"),
            Some(Command::BlockClear)
        );
        assert_eq!(
            bindings.get_command("ctrl+shift+b"),
            Some(Command::BlockToggleBookmark)
        );
        assert_eq!(
            bindings.get_command("ctrl+,"),
            Some(Command::BlockJumpPrevBookmark)
        );
        assert_eq!(
            bindings.get_command("ctrl+."),
            Some(Command::BlockJumpNextBookmark)
        );
        let mut bound_block_commands: Vec<&str> = bindings
            .bindings
            .values()
            .filter(|command| command.starts_with("block:"))
            .map(String::as_str)
            .collect();
        bound_block_commands.sort_unstable();
        assert_eq!(
            bound_block_commands,
            vec![
                "block:clear",
                "block:explain_with_agent",
                "block:fix_with_agent",
                "block:jump_next_bookmark",
                "block:jump_prev_bookmark",
                "block:menu",
                "block:reinput_selected_commands",
                "block:retry_failed",
                "block:search",
                "block:select_all",
                "block:toggle_bookmark",
                "block:toggle_collapse",
            ]
        );
    }

    #[test]
    fn test_conflict_detection() {
        let bindings = KeyBindings::default_bindings();
        let conflicts = bindings.check_conflicts();
        assert!(
            conflicts.is_empty(),
            "Default bindings should have no conflicts"
        );
    }

    #[test]
    fn invalid_user_entries_do_not_discard_valid_overrides() {
        // "ctrl+shift+b" is a valid chord bound to a nonexistent command;
        // "ctrl++x" is genuinely malformed under the family grammar too (a
        // doubled separator mid-chord — not the valid plus-as-key "ctrl++").
        let loaded = KeyBindings::from_toml_with_diagnostics(
            r#"
"shift+ctrl+k" = "session:new"
"ctrl+shift+b" = "command:does-not-exist"
"ctrl++x" = "edit:copy"
"#,
        )
        .expect("valid TOML");

        assert_eq!(
            loaded.bindings.get_command("ctrl+shift+k"),
            Some(Command::SessionNew)
        );
        assert_eq!(loaded.diagnostics.len(), 2);
        assert!(loaded
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.contains("Invalid command")));
        assert!(loaded
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.contains("Invalid shortcut")));
    }

    #[test]
    fn conflicting_normalized_aliases_are_deterministic_and_keep_defaults() {
        let content = r#"
"ctrl+shift+t" = "session:close"
"Shift+Control+T" = "edit:copy"
"Ctrl+F8" = "edit:paste"
"control+f8" = "session:new"
"f9" = "edit:copy"
"#;
        let expected_diagnostics = KeyBindings::from_toml_with_diagnostics(content)
            .unwrap()
            .diagnostics;
        assert_eq!(expected_diagnostics.len(), 2);
        assert!(expected_diagnostics
            .iter()
            .all(|diagnostic| diagnostic.contains("Conflicting shortcuts")));
        for _ in 0..256 {
            let loaded = KeyBindings::from_toml_with_diagnostics(content).unwrap();
            assert!(loaded.usable);
            assert_eq!(loaded.diagnostics, expected_diagnostics);
            assert_eq!(
                loaded.bindings.get_command("ctrl+shift+t"),
                Some(Command::SessionNew)
            );
            assert_eq!(loaded.bindings.get_command("ctrl+f8"), None);
            assert_eq!(loaded.bindings.get_command("f9"), Some(Command::EditCopy));
        }
    }

    #[test]
    fn shared_unbind_tokens_remove_defaults_and_reload_can_restore_them() {
        for token in ["", "false", "none", "disabled", "unbind", " UnBiNd "] {
            let content = format!("\"Shift+Control+T\" = {token:?}\n");
            let loaded = KeyBindings::from_toml_with_diagnostics(&content).unwrap();
            assert!(loaded.usable);
            assert!(loaded.diagnostics.is_empty(), "{token:?}");
            assert_eq!(loaded.bindings.get_command("ctrl+shift+t"), None);
            assert_eq!(loaded.bindings.shortcut_label("session:new"), None);
        }
        let restored = KeyBindings::from_toml_with_diagnostics("").unwrap();
        assert_eq!(
            restored.bindings.get_command("ctrl+shift+t"),
            Some(Command::SessionNew)
        );
    }

    #[test]
    fn equivalent_aliases_merge_and_invalid_aliases_do_not_shadow_valid_entries() {
        let loaded = KeyBindings::from_toml_with_diagnostics(
            r#"
"Ctrl+F8" = "edit:copy"
"control+f8" = "edit:copy"
"Ctrl+Shift+T" = "none"
"control+shift+t" = "disabled"
"Ctrl+F9" = "not:a:command"
"control+f9" = "edit:paste"
"#,
        )
        .unwrap();
        assert_eq!(loaded.diagnostics.len(), 1);
        assert!(loaded.diagnostics[0].contains("Invalid command"));
        assert_eq!(
            loaded.bindings.get_command("ctrl+f8"),
            Some(Command::EditCopy)
        );
        assert_eq!(loaded.bindings.get_command("ctrl+shift+t"), None);
        assert_eq!(
            loaded.bindings.get_command("ctrl+f9"),
            Some(Command::EditPaste)
        );
    }

    #[test]
    fn bind_and_unbind_alias_conflict_does_not_pick_an_arbitrary_winner() {
        let loaded = KeyBindings::from_toml_with_diagnostics(
            "\"ctrl+shift+t\" = \"none\"\n\"Shift+Control+T\" = \"session:close\"\n",
        )
        .unwrap();
        assert_eq!(loaded.diagnostics.len(), 1);
        assert!(loaded.diagnostics[0].contains("Conflicting shortcuts"));
        assert_eq!(
            loaded.bindings.get_command("ctrl+shift+t"),
            Some(Command::SessionNew)
        );
    }

    #[test]
    fn numeric_command_aliases_share_one_action_and_reverse_label() {
        let loaded = KeyBindings::from_toml_with_diagnostics(
            "\"F8\" = \"session:jump:01\"\n\"f8\" = \"session:jump:+1\"\n",
        )
        .unwrap();
        assert!(loaded.diagnostics.is_empty());
        assert_eq!(
            loaded.bindings.get_command("f8"),
            Some(Command::SessionJump(1))
        );
        assert_eq!(
            loaded.bindings.bindings.get("f8").map(String::as_str),
            Some("session:jump:1")
        );
        assert_eq!(
            loaded.bindings.chords_for("session:jump:1"),
            ["Ctrl+2", "F8"]
        );
    }

    #[test]
    fn failed_reload_keeps_last_known_good_and_tracks_only_observed_bytes() {
        let root = ScratchDir::new("last-known-good");
        let path = root.0.join("keybindings.toml");
        write_private(&path, "\"ctrl+shift+k\" = \"session:new\"\n");
        let loaded = KeyBindings::load_path_with_diagnostics(&path);
        assert!(loaded.usable);
        let good_revision = loaded.revision.clone().expect("exact valid revision");
        let mut active = loaded.bindings;
        assert_eq!(
            active.get_command("ctrl+shift+k"),
            Some(Command::SessionNew)
        );

        write_private(&path, b"not = [valid toml");
        let failed = KeyBindings::load_path_with_diagnostics(&path);
        assert!(!failed.usable);
        assert_ne!(failed.revision.as_ref(), Some(&good_revision));
        if failed.usable {
            active = failed.bindings;
        }
        assert_eq!(
            active.get_command("ctrl+shift+k"),
            Some(Command::SessionNew),
            "a parse failure must not replace the live table with defaults"
        );

        // A transient/non-regular read has no revision, so the polling layer
        // will retry instead of mistaking the failure for a successful load.
        let unreadable = KeyBindings::load_path_with_diagnostics(&root.0);
        assert!(!unreadable.usable);
        assert!(unreadable.revision.is_none());
    }

    /// The reverse lookup the palette and the help panel now render from.
    #[test]
    fn shortcut_labels_come_from_the_table_and_never_from_a_default() {
        let mut bindings = KeyBindings::default_bindings();
        assert_eq!(
            bindings.shortcut_label("edit:copy").as_deref(),
            Some("Ctrl+Shift+C")
        );

        // Rebound: the label follows the table, in core's frozen modifier
        // order rather than whatever order the user typed.
        bindings
            .bindings
            .retain(|_, command| command.as_str() != "edit:copy");
        bindings
            .bindings
            .insert("ctrl+shift+alt+y".to_string(), "edit:copy".to_string());
        assert_eq!(
            bindings.shortcut_label("edit:copy").as_deref(),
            Some("Ctrl+Shift+Alt+Y")
        );

        // Unbound: no label at all. Falling back to the shipped default would
        // tell the user the one thing that is certainly wrong.
        bindings
            .bindings
            .retain(|_, command| command.as_str() != "edit:copy");
        assert_eq!(bindings.shortcut_label("edit:copy"), None);
        assert!(bindings.chords_for("edit:copy").is_empty());

        // Aliases render in a stable order — the table is a HashMap, so
        // without the sort the row would shuffle between runs.
        for chord in ["ctrl+alt+y", "ctrl+shift+y", "ctrl+y"] {
            bindings
                .bindings
                .insert(chord.to_string(), "edit:copy".to_string());
        }
        let first = bindings.chords_for("edit:copy");
        assert_eq!(first, ["Ctrl+Alt+Y", "Ctrl+Shift+Y", "Ctrl+Y"]);
        for _ in 0..8 {
            assert_eq!(
                KeyBindings {
                    bindings: bindings.bindings.clone()
                }
                .chords_for("edit:copy"),
                first
            );
        }

        // …and are capped, so one command bound many times cannot grow a row
        // without bound.
        for index in 0..12 {
            bindings
                .bindings
                .insert(format!("ctrl+f{}", index + 1), "edit:copy".to_string());
        }
        assert_eq!(bindings.chords_for("edit:copy").len(), 3);

        // An unparseable stored chord is skipped rather than rendered raw.
        let mut broken = KeyBindings::new();
        broken
            .bindings
            .insert("not a chord".to_string(), "edit:copy".to_string());
        assert_eq!(broken.shortcut_label("edit:copy"), None);
    }

    #[test]
    fn shortcut_display_strips_controls_and_stays_bounded() {
        let shown = bound_shortcut_display(format!("Ctrl+C\u{1b}[31m\u{202e}{}", "k".repeat(400)));
        assert!(!shown.contains('\u{1b}'));
        assert!(!shown.contains('\u{202e}'));
        assert!(shown.len() <= MAX_SHORTCUT_DISPLAY_BYTES);
        assert!(shown.starts_with("Ctrl+C"));
    }

    #[test]
    fn test_command_display() {
        assert_eq!(Command::SessionNew.to_string(), "session:new");
        assert_eq!(Command::SessionJump(3).to_string(), "session:jump:3");
        assert_eq!(Command::SessionLast.to_string(), "session:last");
        assert_eq!(Command::PaneFocusLeft.to_string(), "pane:focus_left");
        assert_eq!(Command::PaneResizeDown.to_string(), "pane:resize_down");
        for action in [Command::AgentResumeCodex, Command::AgentResumeAgy] {
            assert_eq!(action.to_string().parse::<Command>().unwrap(), action);
        }
        assert_eq!(Command::AgentLaunchCodex.to_string(), "agent:launch:codex");
        assert_eq!(Command::AgentLaunchAgy.to_string(), "agent:launch:agy");
        assert_eq!(
            "agent:launch:agy".parse::<Command>().unwrap(),
            Command::AgentLaunchAgy
        );
        assert_eq!(
            Command::AgentLaunchClaude.to_string(),
            "agent:launch:claude"
        );
        assert_eq!(
            Command::AgentLaunchOpenCode.to_string(),
            "agent:launch:opencode"
        );
        assert_eq!(Command::AgentLaunchKimi.to_string(), "agent:launch:kimi");
        assert_eq!(
            "agent:launch:kimi".parse::<Command>().unwrap(),
            Command::AgentLaunchKimi
        );
    }
    #[test]
    fn block_menu_binding_can_be_rebound_or_removed() {
        let mut keys = KeyBindings::default_bindings();
        assert_eq!(keys.get_command("shift+f10"), Some(Command::BlockMenu));
        keys.bindings.remove("shift+f10");
        assert_eq!(keys.shortcut_label("block:menu"), None);
        keys.bindings
            .insert("ctrl+alt+m".into(), "block:menu".into());
        assert_eq!(keys.get_command("ctrl+alt+m"), Some(Command::BlockMenu));
        assert_eq!(keys.get_command("shift+f10"), None);
        assert_eq!(Command::BlockMenu.to_string(), "block:menu");
    }
}
