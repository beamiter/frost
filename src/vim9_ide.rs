//! Real Vim with an independent GUI buffer surface and a typed IDE workbench.
//!
//! Standalone IDE startup never takes the terminal instance lock, restores
//! shell tabs, or persists editor argv. Managed shell entry embeds the same
//! editor in its source pane. Bridge disconnection is not a child exit.

use super::mouse_report_code;
use iced_winit::futures::event::KeyboardMetadata;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use iced::advanced::input_method;
use iced::advanced::widget::{self, operation, Id};
use iced::widget::{
    button, checkbox, column, container, mouse_area, row, scrollable, stack, text, text_input,
    tooltip, Space,
};
use iced::{keyboard, Element, Length, Size, Subscription, Task};
use jterm_core::pty_input::{self, PasteModes, PastePolicy, UnbracketedMultiline};
use jterm_core::vim9::{
    self, parse_vim9_location as goto_position, ProjectEntry, Vim9Command, Vim9EntryRequest,
    Vim9PaletteCommand, Vim9ProjectFile, Vim9ProjectIndex, Vim9ProjectSnapshot, Vim9SearchCase,
    Vim9SearchOptions, Vim9Session, Vim9SimpleQuery, Vim9Snapshot, Vim9WorkbenchAction,
};

use super::{config, native_enter, terminal, terminal_ime, terminal_view};
use super::{Config, Metrics, MouseButton, MouseInput, Session, TermWidget, Theme};

const HEADER: f32 = 38.0;
const TOOLS: f32 = 36.0;
const BUFFERS: f32 = 34.0;
const STATUS: f32 = 28.0;
const SIDEBAR: f32 = 250.0;
const DOCK: f32 = 200.0;
const INPUT_ID: &str = "frost-vim9-input";
const MAX_INPUT: usize = 16 * 1024;
const MAX_QUICK_QUERY: usize = 256;
const QUICK_MATCH_LIMIT: usize = 80;
const QUICK_VISIBLE_ROWS: usize = 8;
// Eight native hits and an explicit route to the full Simple picker.
const SIMPLE_ROW_LIMIT: usize = 9;

fn simple_picker_help(snapshot: &Vim9Snapshot) -> String {
    let mut help = String::from(concat!(
        "@ document symbols · # workspace symbols · ! text · = problems · ~ windows\n",
        "% buffers · ^ TODOs · , recent edits · ; task output · * related files"
    ));
    if Vim9SimpleQuery::extended(snapshot) {
        help.push_str(concat!(
            "\n] compare Git ref · $ commits · + search changed files",
            "\n& quickfix · ' recent files · ? key bindings"
        ));
    }
    if Vim9SimpleQuery::quickfix_results(snapshot) {
        help.push_str("\nType &text to jump to a local quickfix match.");
    }
    if snapshot
        .capabilities
        .iter()
        .any(|id| id.starts_with("simple_test_"))
    {
        help.push_str("\n>tests · run tests, view results or jump to failures");
    }
    if snapshot.workbench.debug_epoch != 0 {
        help.push_str("\n>debug · breakpoints, Python, pytest, variables and stepping");
    }
    if Vim9SimpleQuery::parse("[", snapshot).is_some() {
        help.push_str("\n[ file inspector · try [test login, [git or [error");
        help.push_str("\n>inspector · show or hide the file sidebar");
    }
    help
}

fn simple_result_scope(query: &str) -> &'static str {
    match query.as_bytes().first() {
        Some(b'%') => "Open buffers",
        Some(b'&') => "Quickfix results",
        Some(b'[') => "File inspector",
        Some(b'@') => "Document symbols",
        Some(b'=') => "Problems in this file",
        _ => "Quick Open",
    }
}

fn quick_page_rows(height: f32) -> usize {
    (((height - 280.0).max(44.0) / 44.0) as usize).clamp(1, QUICK_VISIBLE_ROWS)
}

struct RenderSubscription {
    session_id: usize,
    editor: Vim9Session,
}

impl std::hash::Hash for RenderSubscription {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(&self.session_id, state);
        std::hash::Hash::hash(&self.editor.entry_id(), state);
    }
}

fn render_stream(key: &RenderSubscription) -> impl iced::futures::Stream<Item = Message> + use<> {
    use iced::futures::SinkExt;
    let entry_id = key.editor.entry_id();
    let updates = key.editor.watch_render();
    iced::stream::channel(
        1,
        move |mut output: iced::futures::channel::mpsc::Sender<Message>| async move {
            let mut updates = match updates {
                Ok(updates) => updates,
                Err(error) => {
                    log::warn!("Vim render subscription unavailable: {error}");
                    // Do not leave an obsolete native frame visible on failure.
                    let _ = output
                        .send(Message::RenderFrame {
                            entry_id,
                            frame: None,
                        })
                        .await;
                    return;
                }
            };
            // This is an executor waker, not a timer or blocking task. Slow UI
            // consumers coalesce publications instead of queuing old frames.
            while let Some(update) = updates.changed().await {
                if output
                    .send(Message::RenderFrame {
                        entry_id,
                        frame: update.frame,
                    })
                    .await
                    .is_err()
                {
                    break;
                }
            }
        },
    )
}

/// Preserve the pre-existing no-IDE launch path. Once --ide is selected, reject
/// extra options instead of quietly running a different command or project.
fn target_from_args(args: &[OsString]) -> Result<Option<PathBuf>, String> {
    // Leave --terminal's literal directory (including "--ide" after --) to its parser.
    if args.first().is_some_and(|arg| arg == "--terminal") {
        return Ok(None);
    }
    if args.first().and_then(|s| s.to_str()) != Some("--ide") {
        // A literal --ide after the command boundary belongs to the child.
        if args
            .iter()
            .take_while(|s| *s != "-e" && *s != "--execute")
            .any(|s| s == "--ide")
        {
            return Err("Use frost --ide [DIRECTORY|FILE], with --ide first".into());
        }
        return Ok(None);
    }
    let rest = &args[1..];
    let rest = if rest.first().is_some_and(|s| s == "--") {
        &rest[1..]
    } else {
        if rest
            .first()
            .is_some_and(|s| s.to_string_lossy().starts_with('-'))
        {
            return Err("Use frost --ide -- PATH for a filename beginning with '-'".into());
        }
        rest
    };
    if rest.len() > 1 {
        return Err("Vim9 IDE accepts one project directory or file".into());
    }
    Ok(Some(
        rest.first()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(".")),
    ))
}

pub(super) fn run_if_requested() -> Option<iced::Result> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let Some(result) = vim9::forward_shell_vim(&args) {
        let status = result.unwrap_or_else(|error| {
            eprintln!("frost: {error}");
            1
        });
        std::process::exit(status);
    }
    let entry_request = match vim9::shell_vim_request(&args).and_then(|request| match request {
        Some(request) => Ok(Some(request)),
        None => target_from_args(&args).map(|target| target.map(Vim9EntryRequest::command_line)),
    }) {
        Ok(Some(request)) => request,
        Ok(None) => return None,
        Err(error) => {
            eprintln!("frost: {error}");
            std::process::exit(2);
        }
    };
    // A Vim invoked from a real shell must finish with Vim's actual status, so
    // `vim file && build` and `:cq` keep their normal command-line semantics.
    let shell_status = entry_request
        .is_shell_command()
        .then(|| std::sync::Arc::new(std::sync::atomic::AtomicI32::new(1)));
    let application_status = shell_status.clone();
    let loaded = Config::load_with_diagnostics();
    let mut config = loaded.config;
    // These changes are process-local. There is no config writer in this app.
    config.block_mode = false;
    config.terminal_mode = Some(config::TerminalMode::Normal);
    config.disable_alt_screen = false;
    config.ascii_organism_enabled = false;
    let native = native_enter::install();
    let size = Size::new(
        config.initial_width.max(1000.0),
        config.initial_height.max(700.0),
    );
    let window = iced::window::Settings {
        size,
        min_size: Some(Size::new(480.0, 320.0)),
        exit_on_close_request: false,
        // A static ASCII window title avoids platform decoration font fallback
        // problems; real filenames are drawn by Iced in the workbench itself.
        decorations: true,
        platform_specific: iced::window::settings::PlatformSpecific {
            application_id: super::WINDOW_APP_ID.into(),
            ..Default::default()
        },
        icon: iced::window::icon::from_file_data(
            super::WINDOW_ICON_PNG,
            Some(image::ImageFormat::Png),
        )
        .ok(),
        ..Default::default()
    };
    let entry = std::sync::Mutex::new(Some(entry_request));
    let result = iced::application(
        move || {
            Ide::new(
                entry
                    .lock()
                    .expect("IDE launch lock")
                    .take()
                    .expect("explicit IDE launch is consumed once"),
                None,
                config.clone(),
                loaded.diagnostic.clone(),
                native.clone(),
                size,
                application_status.clone(),
            )
        },
        Ide::update,
        Ide::view,
    )
    .title("Frost - Vim9 IDE")
    .theme(Ide::native_theme)
    .subscription(Ide::subscription)
    .antialiasing(false)
    .window(window)
    .run();
    if result.is_ok() {
        if let Some(status) = shell_status {
            std::process::exit(status.load(std::sync::atomic::Ordering::Relaxed));
        }
    }
    Some(result)
}

/// The ordinary terminal's launcher never injects a command into its shell.
/// Reap the separate process without tying its lifetime to a terminal pane.
pub(super) fn entry_from_terminal(app: &mut super::Frost) -> Option<Vim9EntryRequest> {
    let target = app.sessions.get(app.active).and_then(|session| {
        if session.managed_remote
            || session.observed_ssh_command().is_some()
            || matches!(
                session.fg_proc_cache.as_deref(),
                Some("ssh" | "mosh" | "telnet")
            )
        {
            return None;
        }
        session
            .cwd()
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
    });
    let Some(target) = target else {
        app.push_toast(
            "Select a local terminal, or run frost --ide /path/to/project",
            super::ToastKind::Warning,
        );
        return None;
    };
    Some(Vim9EntryRequest::user_action(target))
}

pub(super) fn open_from_terminal(app: &mut super::Frost, request: Vim9EntryRequest) {
    let spawn = std::env::current_exe().and_then(|executable| {
        std::process::Command::new(executable)
            .arg("--ide")
            .arg(request.target())
            .current_dir(request.target())
            .spawn()
    });
    match spawn {
        Ok(mut child) => {
            let _ = std::thread::Builder::new()
                .name("vim9-window-reaper".into())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
        Err(error) => app.push_toast(
            format!("Cannot open Vim9 IDE: {error}"),
            super::ToastKind::Warning,
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FormKind {
    QuickOpen,
    Goto,
    Open,
    Search,
    Build,
    SaveAndBuild,
    Rename,
}
impl FormKind {
    fn label(self) -> &'static str {
        match self {
            Self::QuickOpen => "Quick open",
            Self::Goto => "Go to line",
            Self::Open => "Open file",
            Self::Search => "Search project",
            Self::Build => "Build / test",
            Self::SaveAndBuild => "Save all and build",
            Self::Rename => "Rename symbol",
        }
    }
    fn help(self) -> &'static str {
        match self {
            Self::QuickOpen => {
                "Find file[:line[:column]], :line[:column] in the current buffer, or >command. Columns are Vim byte columns. ↑ / ↓ selects; Enter confirms; Esc returns to Vim."
            }
            Self::Goto => {
                "Enter a line or line:column. The column is a Vim byte column. The current buffer stays open."
            }
            Self::Open => {
                "Enter a local filename. New files require an existing parent directory. Vim retains its normal unsaved-buffer checks."
            }
            Self::Search => {
                "Search project text using ripgrep. Choose literal or regular expression matching and an optional file glob. Results replace Vim's quickfix list."
            }
            Self::Build => {
                "Review this shell command before running it. Empty uses Vim's makeprg. Nothing is saved or executed automatically."
            }
            Self::SaveAndBuild => {
                "Save all buffers, then run this reviewed build command. If saving fails, the build will not start."
            }
            Self::Rename => "Requires a configured Vim9 LSP provider. Enter the new symbol name.",
        }
    }
}
#[derive(Debug, Clone)]
struct Form {
    kind: FormKind,
    pressed_shortcut: Option<WorkbenchShortcut>,
    command_source: Option<WorkbenchSource>,
    simple_rows: Vec<Vim9SimpleQuery>,
    simple_scroll: f32,
    pressed_query: Option<Vim9SimpleQuery>,
    value: String,
    selected: usize,
    error: Option<String>,
}

impl Form {
    fn new(kind: FormKind, value: String) -> Self {
        Self {
            kind,
            pressed_shortcut: None,
            command_source: None,
            simple_rows: Vec::new(),
            simple_scroll: 0.0,
            pressed_query: None,
            value,
            selected: 0,
            error: None,
        }
    }

    // Capture the source only on edits. An index refresh or a newer snapshot
    // cannot retarget the row or silently switch it to a project file.
    fn set_input(&mut self, value: String, snapshot: &Vim9Snapshot) {
        self.pressed_shortcut = None;
        self.pressed_query = None;
        self.value = if self.kind == FormKind::QuickOpen {
            // Keep one excess character to reject an oversized Simple paste
            // instead of sending a shortened query.
            let value = bounded_quick_query(value, MAX_QUICK_QUERY + 1);
            // Iced can publish unchanged contents on Delete at the end.
            // This must preserve the original binding, even after a reload.
            if self.value == value {
                return;
            }
            self.command_source = Some(WorkbenchShortcut::source(snapshot));
            self.simple_rows = Vim9SimpleQuery::parse(&value, snapshot)
                .map(|query| query.rows(snapshot, SIMPLE_ROW_LIMIT))
                .unwrap_or_default();
            if !self.simple_rows.is_empty() {
                value
            } else {
                bounded_quick_query(value, MAX_QUICK_QUERY)
            }
        } else {
            bounded_input(value)
        };
        self.error = None;
        self.selected = 0;
        self.simple_scroll = 0.0;
    }

    fn move_simple_selection(&mut self, delta: isize) {
        self.pressed_query = None;
        self.error = None;
        self.selected = moved_selection(self.selected, delta, self.simple_rows.len());
    }

    fn scroll_simple(&mut self, picker: &Vim9SimpleQuery, delta: iced::mouse::ScrollDelta) {
        // Iced can deliver wheel and text-input events together. The last
        // row identifies the painted search, including its Vim source.
        if self.simple_rows.len() < 2 || self.simple_rows.last() != Some(picker) {
            return;
        }
        let rows = match delta {
            iced::mouse::ScrollDelta::Lines { y, .. } => -y,
            iced::mouse::ScrollDelta::Pixels { y, .. } => -y / 32.0,
        };
        if rows.is_finite() && rows != 0.0 {
            self.simple_scroll += rows;
            let step = self.simple_scroll.trunc() as isize;
            self.simple_scroll = self.simple_scroll.fract();
            if step != 0 {
                self.move_simple_selection(step);
            }
        }
    }

    fn command_reason(
        &self,
        command: Vim9PaletteCommand,
        snapshot: &Vim9Snapshot,
    ) -> Option<&'static str> {
        if matches!(command, Vim9PaletteCommand::Workbench(_))
            && self.command_source != Some(WorkbenchShortcut::source(snapshot))
        {
            return Some("Vim source changed. Edit the query or reopen Quick Open.");
        }
        command.unavailable_reason(snapshot)
    }

    fn file_shortcut(
        &self,
        event: &keyboard::Event,
        snapshot: &Vim9Snapshot,
    ) -> Option<Vim9SimpleQuery> {
        let keyboard::Event::KeyPressed {
            key: keyboard::Key::Character(text),
            modifiers,
            repeat: false,
            ..
        } = event
        else {
            return None;
        };
        if self.kind != FormKind::QuickOpen
            || *modifiers != keyboard::Modifiers::CTRL
            || text.len() != 1
        {
            return None;
        }
        let action = vim9::Vim9FileAction::from_key(text.chars().next()?)?;
        self.simple_rows
            .get(self.selected)?
            .file_action(action, snapshot)
    }

    fn peek_command(&self, snapshot: &Vim9Snapshot) -> Result<Vim9Command, &'static str> {
        self.simple_rows
            .get(self.selected)
            .and_then(|item| item.peek(snapshot))
            .ok_or("Select a current file item to preview.")?
            .command(snapshot)
    }

    fn quick_action_command(&self, snapshot: &Vim9Snapshot) -> Result<Vim9Command, &'static str> {
        if self.simple_rows.is_empty() {
            return quick_palette_command(self, None, snapshot);
        }
        self.simple_rows
            .get(self.selected)
            .ok_or("Choose a Simple result")?
            .command(snapshot)
    }
}

enum Submission {
    Open,
    Peek,
    File(Vim9SimpleQuery),
}

// Bind both Quick Open rows and shortcuts to the source the user saw.
// A delayed click or Enter must never run a different nearest test.
type WorkbenchSource = (i64, i64, u64, u64, u64, u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WorkbenchShortcut {
    action: Vim9WorkbenchAction,
    source: WorkbenchSource,
}

impl WorkbenchShortcut {
    fn source(snapshot: &Vim9Snapshot) -> WorkbenchSource {
        (
            snapshot.window,
            snapshot.buffer,
            snapshot.changedtick,
            snapshot.line,
            snapshot.column,
            snapshot.workbench.debug_epoch,
        )
    }

    fn available<'a>(
        picker: &Form,
        snapshot: &'a Vim9Snapshot,
    ) -> impl Iterator<Item = (Self, &'static str)> + 'a {
        let show = picker.kind == FormKind::QuickOpen && picker.value.is_empty();
        let source = Self::source(snapshot);
        Vim9WorkbenchAction::QUICK_ACTIONS
            .into_iter()
            .filter(move |(action, _)| {
                show && Vim9PaletteCommand::Workbench(*action)
                    .unavailable_reason(snapshot)
                    .is_none()
            })
            .map(move |(action, label)| (Self { action, source }, label))
    }

    fn command(self, picker: &Form, snapshot: &Vim9Snapshot) -> Result<Vim9Command, &'static str> {
        if picker.kind != FormKind::QuickOpen
            || !picker.value.is_empty()
            || self.source != Self::source(snapshot)
        {
            return Err("The Vim source or query changed. Choose an action again.");
        }
        Vim9PaletteCommand::Workbench(self.action).command(snapshot)
    }
}

#[derive(Clone, Debug)]
pub(super) enum PaletteClick {
    Result {
        command: Vim9PaletteCommand,
        query: String,
    },
    Shortcut(WorkbenchShortcut),
    Simple(Vim9SimpleQuery),
}

impl PaletteClick {
    fn resolve(
        self,
        form: &mut Form,
        snapshot: &Vim9Snapshot,
    ) -> Option<Result<Vim9Command, &'static str>> {
        match self {
            Self::Result { command, query } => quick_palette_click(form, &query, command, snapshot),
            // The row may have reflowed between the press and release.
            Self::Shortcut(shortcut) => (form.pressed_shortcut.take() == Some(shortcut)
                && form.kind == FormKind::QuickOpen
                && form.value.is_empty())
            .then(|| shortcut.command(form, snapshot)),
            Self::Simple(query) => (form.pressed_query.take().as_ref() == Some(&query)
                && form.kind == FormKind::QuickOpen
                && form.simple_rows.iter().any(|shown| {
                    shown == &query
                        || shown.peek(snapshot).as_ref() == Some(&query)
                        || shown.file_actions(snapshot).into_iter().any(|action| {
                            shown.file_action(action, snapshot).as_ref() == Some(&query)
                        })
                }))
            .then(|| query.command(snapshot)),
        }
    }
}

// Iced may reuse the same widget when the query changes while the mouse
// button is down. Bind both the result and its footer to the pressed row.
fn simple_picker_button(
    query: &Vim9SimpleQuery,
    enabled: bool,
    selected: bool,
    width: Length,
    label: String,
) -> Element<'static, Message> {
    let body = container(text(label).size(14).wrapping(text::Wrapping::None))
        .width(width)
        .clip(true)
        .padding([5, 8]);
    if !enabled {
        return body.style(container::secondary).into();
    }
    mouse_area(body.style(if selected {
        container::primary
    } else {
        container::transparent
    }))
    .interaction(iced::mouse::Interaction::Pointer)
    .on_press(Message::QuickQueryPress(Some(query.clone())))
    .on_exit(Message::QuickQueryPress(None))
    .on_release(Message::QuickPaletteCommand(PaletteClick::Simple(
        query.clone(),
    )))
    .into()
}

#[derive(Debug, Clone)]
pub(super) enum Message {
    Terminal(Box<super::Message>),
    Tick,
    ScrollFrame,
    RenderFrame {
        entry_id: uuid::Uuid,
        frame: Option<std::sync::Arc<vim9::Vim9RenderFrame>>,
    },
    Keyboard(
        iced::window::Id,
        keyboard::Event,
        bool,
        Option<KeyboardMetadata>,
    ),
    Modifiers(keyboard::Modifiers),
    Ime(input_method::Event),
    CancelledCommit,
    Focus(bool),
    Resize(Size),
    WindowResize(Size),
    Close,
    NativeWheel(crate::vim9_buffer::NativeWheel),
    NativeMouse(crate::vim9_buffer::NativeInput),
    // Keep the original press until the workspace has focused its source pane.
    BodyMouse {
        entry_id: Option<uuid::Uuid>,
        input: MouseInput,
        snapshot: crate::vim9_buffer::BodyMouseSnapshot,
    },
    Command(Vim9Command),
    ShowForm(FormKind),
    FormInput(String),
    SearchCase(Vim9SearchCase),
    SearchRegex(bool),
    SearchWholeWord(bool),
    SearchGlob(String),
    SubmitForm,
    CancelForm,
    RefreshIndex,
    QuickOpenFile {
        path: PathBuf,
        query: String,
    },
    QuickShortcutPress(Option<WorkbenchShortcut>),
    QuickQueryPress(Option<Vim9SimpleQuery>),
    QuickPaletteCommand(PaletteClick),
    QuickWorkbenchSection {
        query: String,
        previous_query: String,
    },
    MoveQuickSelection(isize),
    ScrollSimple(Vim9SimpleQuery, iced::mouse::ScrollDelta),
    Browse(PathBuf),
    Directory(u64, Result<(PathBuf, Vec<ProjectEntry>), String>),
    OpenFile(PathBuf),
    Pasted(u64, Option<String>),
    ToggleFiles,
    ToggleDock,
    OutputTab(bool),
    DismissError,
}

pub(super) struct Ide {
    embedded: bool,
    completion: Option<vim9::Vim9ShellCompletion>,
    config: Config,
    theme: Theme,
    metrics: Metrics,
    mono: iced::Font,
    cjk: Option<iced::Font>,
    symbol: Option<iced::Font>,
    math: Option<iced::Font>,
    nerd: Option<iced::Font>,
    session: Option<Session>,
    editor: Option<Vim9Session>,
    snapshot: Vim9Snapshot,
    render_frame: Option<std::sync::Arc<vim9::Vim9RenderFrame>>,
    render_subscribed: bool,
    scroll: std::cell::RefCell<crate::vim9_buffer::ScrollState>,
    root: PathBuf,
    directory: PathBuf,
    entries: Vec<ProjectEntry>,
    scan_busy: bool,
    scan_epoch: u64,
    queued_scan: Option<(u64, PathBuf)>,
    files_open: bool,
    dock_open: bool,
    output_tab: bool,
    form: Option<Form>,
    project_index: Option<Vim9ProjectIndex>,
    project: Vim9ProjectSnapshot,
    quick_matches: Vec<Vim9ProjectFile>,
    build_command: String,
    search_query: String,
    search_options: Vim9SearchOptions,
    error: Option<String>,
    size: Size,
    focused: bool,
    modifiers: keyboard::Modifiers,
    native_enter: native_enter::SharedOwnership,
    ime: terminal_ime::Ownership,
    keyboard_reports: super::keyboard_reports::Reports,
    input_epoch: u64,
    gestures: [Option<super::TerminalMouseGesture>; 3],
    blink_started: Instant,
    blink_on: bool,
    child_exited: bool,
    shell_status: Option<std::sync::Arc<std::sync::atomic::AtomicI32>>,
    workspace_store: vim9::Vim9WorkspaceStateStore,
    workspace_focus_pending: Option<vim9::Vim9WorkbenchFocus>,
    project_width: f32,
    output_height: f32,
}

fn accepts_render_entry(active: Option<uuid::Uuid>, incoming: uuid::Uuid, exited: bool) -> bool {
    !exited && active == Some(incoming)
}

impl Drop for Ide {
    fn drop(&mut self) {
        let _ = self.workspace_store.flush();
        if let Some(editor) = &self.editor {
            editor.revoke();
        }
    }
}

#[cfg(test)]
fn chrome(
    size: Size,
    presentation: &vim9::Vim9UiConfig,
    files_open: bool,
    dock_open: bool,
) -> (f32, f32) {
    chrome_with_sizes(size, presentation, files_open, dock_open, SIDEBAR, DOCK)
}

fn chrome_with_sizes(
    size: Size,
    presentation: &vim9::Vim9UiConfig,
    files_open: bool,
    dock_open: bool,
    project_width: f32,
    output_height: f32,
) -> (f32, f32) {
    let sidebar = if files_open && size.width >= 820.0 {
        project_width.min((size.width - 400.0).max(120.0))
    } else {
        0.0
    };
    let dock = if dock_open && size.height >= 580.0 {
        output_height.min((size.height - 320.0).max(80.0))
    } else {
        0.0
    };
    let vertical = if presentation.toolbar {
        HEADER + TOOLS
    } else {
        0.0
    } + if presentation.buffer_tabs {
        BUFFERS
    } else {
        0.0
    } + if presentation.status_bar { STATUS } else { 0.0 }
        + dock;
    (sidebar, vertical)
}

fn restored_workspace_form(
    focus: vim9::Vim9WorkbenchFocus,
    tools: bool,
    files: bool,
) -> Option<FormKind> {
    match focus {
        vim9::Vim9WorkbenchFocus::Search if tools => Some(FormKind::Search),
        vim9::Vim9WorkbenchFocus::Build if tools => Some(FormKind::Build),
        vim9::Vim9WorkbenchFocus::Files if files => Some(FormKind::QuickOpen),
        _ => None,
    }
}

#[test]
fn workspace_layout_and_focus_restore_respect_available_space() {
    let config = vim9::Vim9UiConfig::default();
    let normal = chrome_with_sizes(Size::new(1200.0, 900.0), &config, true, true, 360.0, 280.0);
    let bounded = chrome_with_sizes(Size::new(900.0, 600.0), &config, true, true, 1200.0, 1200.0);
    assert_eq!(normal.0, 360.0);
    assert_eq!(bounded.0, 500.0);
    assert_eq!(normal.1, bounded.1); // both reserve 280px output plus identical chrome
    use vim9::Vim9WorkbenchFocus::*;
    assert_eq!(
        restored_workspace_form(Search, true, true),
        Some(FormKind::Search)
    );
    assert_eq!(
        restored_workspace_form(Build, true, true),
        Some(FormKind::Build)
    );
    assert_eq!(
        restored_workspace_form(Files, true, true),
        Some(FormKind::QuickOpen)
    );
    assert_eq!(restored_workspace_form(Search, false, true), None);
    assert_eq!(restored_workspace_form(Output, true, true), None);
}

fn visible_label(value: &str) -> String {
    safe_label(value, Some(240))
}

fn safe_label(value: &str, limit: Option<usize>) -> String {
    let mut result = String::new();
    for character in value.chars().take(limit.unwrap_or(usize::MAX)) {
        if character.is_control()
            || matches!(character, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        {
            result.push_str(&format!("\\u{{{:x}}}", character as u32));
        } else {
            result.push(character);
        }
    }
    if limit.is_some_and(|limit| value.chars().count() > limit) {
        result.push('…');
    }
    result
}

fn diagnostic_kind(kind: &str) -> (&'static str, iced::Color) {
    let (label, rgb) = match kind.chars().next().map(|ch| ch.to_ascii_uppercase()) {
        Some('E') => ("E · Error", [226, 129, 114]),
        Some('W') => ("W · Warning", [225, 190, 106]),
        Some('I' | 'N') => ("I · Information", [133, 183, 231]),
        _ => ("• Problem", [174, 185, 199]),
    };
    (label, iced::Color::from_rgb8(rgb[0], rgb[1], rgb[2]))
}

fn diagnostic_path(path: &str, root: &Path) -> String {
    let path = Path::new(path);
    visible_label(&path.strip_prefix(root).unwrap_or(path).to_string_lossy())
}

fn diagnostic_detail(issue: &vim9::Vim9Diagnostic) -> String {
    format!(
        "{}:{}:{}\n{}",
        safe_label(&issue.filename, None),
        issue.line,
        issue.column,
        safe_label(&issue.text, None)
    )
}

/// The diagnostics list can merge quickfix, location-list and LSP entries.
/// Report an empty project search only for the list that search published.
fn search_has_no_matches(snapshot: &Vim9Snapshot) -> bool {
    let search = &snapshot.search;
    let quickfix = &snapshot.quickfix;
    !search.query.is_empty()
        && !search.running
        && !search.cancelled
        && search.exit_code == 1
        && search.count == 0
        && quickfix.source == "search"
        && quickfix.count == 0
        && quickfix.title == format!("Search: {}", search.query)
}

fn bounded_input(value: String) -> String {
    bounded_text(value, MAX_INPUT)
}

/// Quick Open counts Unicode scalars independently of the byte budget used
/// by command/search forms.
fn bounded_quick_query(mut value: String, limit: usize) -> String {
    if let Some((end, _)) = value.char_indices().nth(limit) {
        value.truncate(end);
    }
    value
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchFeedbackState {
    Running,
    Cancelled,
    Failed,
    Completed,
}

fn search_feedback_state(search: &vim9::Vim9Search) -> SearchFeedbackState {
    if search.running {
        SearchFeedbackState::Running
    } else if search.cancelled {
        SearchFeedbackState::Cancelled
    } else if !search.errors.is_empty() || !(0..=1).contains(&search.exit_code) {
        SearchFeedbackState::Failed
    } else {
        SearchFeedbackState::Completed
    }
}

// Successful ripgrep exits publish collected results even when the reader reports errors.
fn search_failure_detail(exit_code: i32) -> &'static str {
    if (0..=1).contains(&exit_code) {
        "reported errors; results may be incomplete"
    } else {
        "failed; previous quickfix kept"
    }
}

fn search_options_summary(options: &Vim9SearchOptions) -> String {
    let matching = if options.regex { "Regex" } else { "Literal" };
    let case = match options.case {
        Vim9SearchCase::Smart => "Smart case",
        Vim9SearchCase::Sensitive => "Match case",
        Vim9SearchCase::Ignore => "Ignore case",
    };
    format!(
        "{matching} · {case}{} · Files: {}",
        if options.whole_word {
            " · Whole word"
        } else {
            ""
        },
        if options.glob.is_empty() {
            "all eligible files".to_owned()
        } else {
            visible_label(&options.glob)
        }
    )
}

fn bounded_text(mut value: String, limit: usize) -> String {
    if value.len() > limit {
        let mut end = limit;
        while !value.is_char_boundary(end) {
            end -= 1;
        }
        value.truncate(end);
    }
    value
}

/// Revalidate the current query and selected path before either keyboard or
/// pointer confirmation. A previous list must never supply a stale target.
fn quick_open_command(
    project: &Vim9ProjectSnapshot,
    value: &str,
    selected_path: Option<&Path>,
) -> Result<Vim9Command, &'static str> {
    let query = project.quick_open_query(value)?;
    if query.current_buffer {
        return query.command(None);
    }
    let matches = project.matches(&query.file_query, QUICK_MATCH_LIMIT);
    let file = matches
        .iter()
        .find(|file| Some(file.path.as_path()) == selected_path);
    query.command(file)
}

/// Resolve against the current filter and editor state. Neither a stale row
/// identity nor a previously available capability may acquire a new action.
fn quick_palette_command(
    form: &Form,
    clicked: Option<Vim9PaletteCommand>,
    snapshot: &Vim9Snapshot,
) -> Result<Vim9Command, &'static str> {
    let query = vim9::vim9_palette_query(&form.value).ok_or("Type > to search editor commands")?;
    let matches = vim9::vim9_palette_matches(query, usize::MAX);
    let command = match clicked {
        Some(command) => matches.into_iter().find(|candidate| *candidate == command),
        None => matches.get(form.selected).copied(),
    }
    .ok_or("Choose a matching editor command")?;
    if let Some(reason) = form.command_reason(command, snapshot) {
        return Err(reason);
    }
    command.command(snapshot)
}

fn quick_palette_click(
    form: &Form,
    query: &str,
    command: Vim9PaletteCommand,
    snapshot: &Vim9Snapshot,
) -> Option<Result<Vim9Command, &'static str>> {
    (form.kind == FormKind::QuickOpen && form.value == query)
        .then(|| quick_palette_command(form, Some(command), snapshot))
}

fn select_workbench_section(
    form: &mut Form,
    previous_query: &str,
    query: &str,
    snapshot: &Vim9Snapshot,
) -> bool {
    if form.kind != FormKind::QuickOpen
        || form.value != previous_query
        || !snapshot
            .workbench
            .sections()
            .iter()
            .any(|section| section.query == query)
    {
        return false;
    }
    form.set_input(query.to_owned(), snapshot);
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shortcut {
    Form(FormKind),
    Save,
    SaveAll,
    NextBuffer,
    PreviousBuffer,
    CloseCurrentBuffer,
    NextProblem,
    PreviousProblem,
    NavigateBack,
    NavigateForward,
    ToggleFiles,
    ToggleDock,
    FontIncrease,
    FontDecrease,
    FontReset,
}

fn diagnostic_shortcuts_enabled(visible: bool, mode: &str) -> bool {
    // Terminal job/normal mode owns F8, including SimpleTerminal's popup.
    visible && mode != "t" && !mode.starts_with("nt")
}

fn native_shortcut(
    key: &keyboard::Key,
    modifiers: keyboard::Modifiers,
    tool_panel_visible: bool,
) -> Option<Shortcut> {
    use keyboard::key::Named;
    if modifiers.alt() && !modifiers.control() && !modifiers.shift() && !modifiers.logo() {
        return match key {
            keyboard::Key::Named(Named::ArrowLeft) => Some(Shortcut::NavigateBack),
            keyboard::Key::Named(Named::ArrowRight) => Some(Shortcut::NavigateForward),
            _ => None,
        };
    }
    if modifiers.alt() || modifiers.logo() {
        return None;
    }
    if tool_panel_visible && *key == keyboard::Key::Named(Named::F8) && !modifiers.control() {
        return Some(if modifiers.shift() {
            Shortcut::PreviousProblem
        } else {
            Shortcut::NextProblem
        });
    }
    if !modifiers.control() {
        return None;
    }
    if let keyboard::Key::Character(value) = key {
        match value.as_str() {
            "+" => return Some(Shortcut::FontIncrease),
            "=" => return Some(Shortcut::FontIncrease),
            "-" if !modifiers.shift() => return Some(Shortcut::FontDecrease),
            "0" if !modifiers.shift() => return Some(Shortcut::FontReset),
            _ => {}
        }
    }
    if !modifiers.shift() {
        return matches!(key, keyboard::Key::Character(value) if value.eq_ignore_ascii_case("s"))
            .then_some(Shortcut::Save);
    }
    match key {
        keyboard::Key::Named(Named::PageUp) => Some(Shortcut::PreviousBuffer),
        keyboard::Key::Named(Named::PageDown) => Some(Shortcut::NextBuffer),
        keyboard::Key::Character(value) => match value.to_ascii_lowercase().as_str() {
            "p" => Some(Shortcut::Form(FormKind::QuickOpen)),
            "g" => Some(Shortcut::Form(FormKind::Goto)),
            "o" => Some(Shortcut::Form(FormKind::Open)),
            "f" => Some(Shortcut::Form(FormKind::Search)),
            "b" => Some(Shortcut::Form(FormKind::Build)),
            "s" => Some(Shortcut::SaveAll),
            "w" => Some(Shortcut::CloseCurrentBuffer),
            "e" => Some(Shortcut::ToggleFiles),
            "j" => Some(Shortcut::ToggleDock),
            _ => None,
        },
        _ => None,
    }
}

fn moved_selection(current: usize, delta: isize, count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    current.saturating_add_signed(delta).min(count - 1)
}

fn quick_window(selected: usize, count: usize, rows: usize) -> std::ops::Range<usize> {
    let rows = rows.max(1);
    let start = selected
        .saturating_sub(rows / 2)
        .min(count.saturating_sub(rows));
    start..(start + rows).min(count)
}

fn editor_session(
    editor: &Vim9Session,
    config: &Config,
    clean: bool,
    start: Option<crate::codex_preview::VimStart>,
) -> anyhow::Result<Session> {
    let launch = editor.launch();
    let mut argv = vec![launch.program.clone()];
    if clean {
        argv.extend(["-u", "NONE", "-i", "NONE", "-n"].map(str::to_owned));
    }
    argv.extend(launch.args.iter().cloned());
    crate::codex_preview::position_vim(&mut argv, start);
    let env: Vec<_> = launch
        .env
        .iter()
        .filter_map(|entry| entry.split_once('='))
        .collect();
    Session::spawn_argv_env(
        config,
        1,
        100,
        30,
        editor.root().to_str(),
        Some(&argv),
        &env,
        None,
    )
}

impl Ide {
    pub(super) fn embedded(
        request: Vim9EntryRequest,
        start: Option<crate::codex_preview::VimStart>,
        completion: Option<vim9::Vim9ShellCompletion>,
        mut config: Config,
        native: native_enter::SharedOwnership,
        size: Size,
    ) -> (Self, Task<Message>) {
        config.block_mode = false;
        config.terminal_mode = Some(config::TerminalMode::Normal);
        config.disable_alt_screen = false;
        config.ascii_organism_enabled = false;
        let (mut editor, task) = Self::new(request, start, config, None, native, size, None);
        editor.embedded = true;
        editor.completion = completion;
        if editor.session.is_none() {
            editor.child_exited = true;
            if let Some(completion) = editor.completion.take() {
                completion.finish(1);
            }
        }
        (editor, task)
    }

    pub(super) fn finished(&self) -> bool {
        self.child_exited
    }

    pub(super) fn cancel_body_pointer(&mut self) {
        // An overlay may close only an accepted app press, at its last
        // accepted cell. Never dispatch the hidden event's coordinates.
        self.retire_gestures();
        self.scroll.borrow_mut().clear();
        self.invalidate_input();
    }

    pub(super) fn set_workspace_modifiers(&mut self, modifiers: keyboard::Modifiers) {
        self.modifiers = modifiers;
        self.scroll.borrow_mut().seed_modifiers(modifiers);
    }

    pub(super) fn accepts_body_mouse(&self, entry_id: Option<uuid::Uuid>) -> bool {
        entry_id.is_some()
            && self.editor.as_ref().map(Vim9Session::entry_id) == entry_id
            && !self.child_exited
            && self.session.is_some()
            && self.form.is_none()
    }

    fn body_mouse_message(&self, input: MouseInput) -> Message {
        Message::BodyMouse {
            entry_id: self.editor.as_ref().map(Vim9Session::entry_id),
            input,
            snapshot: self.scroll.borrow().capture_body_mouse(),
        }
    }

    pub(super) fn focus_embedded(&mut self, focused: bool) {
        if focused != self.focused {
            self.focused = focused;
            self.retire_gestures();
            self.scroll.borrow_mut().clear();
            self.invalidate_input();
            self.sync_ime();
        }
    }

    pub(super) fn embedded_view(&self, modifiers: keyboard::Modifiers) -> Element<'_, Message> {
        self.scroll.borrow_mut().seed_modifiers(modifiers);
        iced::widget::sensor(self.view())
            .on_show(Message::Resize)
            .on_resize(Message::Resize)
            .into()
    }

    fn new(
        request: Vim9EntryRequest,
        start: Option<crate::codex_preview::VimStart>,
        config: Config,
        diagnostic: Option<String>,
        native_enter: native_enter::SharedOwnership,
        size: Size,
        shell_status: Option<std::sync::Arc<std::sync::atomic::AtomicI32>>,
    ) -> (Self, Task<Message>) {
        let theme = Theme::get_theme(&config.theme).unwrap_or_default();
        let mono = super::resolve_mono_font(&config.font_family);
        let metrics = Metrics::with_font(
            mono,
            Config::clamp_font_size(config.font_size),
            config.line_spacing,
            config.padding,
            false,
        );
        let mut error = diagnostic;
        let mut session = None;
        let mut editor = None;
        let mut root = request.target().to_owned();
        match Vim9Session::start(request) {
            Ok(controller) => {
                root = controller.root().to_owned();
                match editor_session(&controller, &config, false, start) {
                    Ok(mut terminal) => {
                        super::apply_theme_colors(&mut terminal.terminal, &theme);
                        terminal.refresh();
                        session = Some(terminal);
                        editor = Some(controller);
                    }
                    Err(failure) => error = Some(failure.to_string()),
                }
            }
            Err(failure) => error = Some(failure.to_string()),
        }
        let build_command = if root.join("Cargo.toml").is_file() {
            "cargo check --message-format=short".into()
        } else {
            String::new()
        };
        let mut workspace_store = vim9::Vim9WorkspaceStateStore::new(&root, "frost");
        let workspace = workspace_store.restore(vim9::Vim9WorkspaceState::for_config(&config.vim9));
        let files_open = workspace.files_visible;
        let dock_open = workspace.output_visible;
        let mut config = config;
        config.vim9.tool_panel = workspace.tools_visible;
        let mut state = Self {
            embedded: false,
            completion: None,
            config,
            theme,
            metrics,
            mono,
            cjk: super::resolve_optional_font(Config::cjk_monospace_font_family()),
            symbol: super::resolve_optional_font(Config::symbol_monospace_font_family()),
            math: super::resolve_optional_font(Config::math_symbol_font_family()),
            nerd: super::resolve_optional_font(Config::nerd_symbol_font_family()),
            session,
            editor,
            snapshot: Vim9Snapshot::default(),
            render_frame: None,
            render_subscribed: false,
            scroll: std::cell::RefCell::new(crate::vim9_buffer::ScrollState::default()),
            directory: root.clone(),
            root: root.clone(),
            entries: Vec::new(),
            scan_busy: false,
            scan_epoch: 0,
            queued_scan: None,
            files_open,
            dock_open,
            output_tab: workspace.output_tab,
            form: None,
            project_index: None,
            project: Vim9ProjectSnapshot::default(),
            quick_matches: Vec::new(),
            build_command,
            search_query: workspace.search_query,
            search_options: workspace.search_options,
            error,
            size,
            focused: true,
            modifiers: keyboard::Modifiers::default(),
            native_enter,
            ime: terminal_ime::Ownership::default(),
            keyboard_reports: super::keyboard_reports::Reports::default(),
            input_epoch: 0,
            gestures: [None; 3],
            blink_started: Instant::now(),
            blink_on: true,
            child_exited: false,
            shell_status,
            workspace_store,
            workspace_focus_pending: Some(workspace.focus),
            project_width: f32::from(workspace.project_width.unwrap_or(SIDEBAR as u16)),
            output_height: f32::from(workspace.output_height.unwrap_or(DOCK as u16)),
        };
        state.resize();
        state.sync_ime();
        let task = if state.session.is_none() && state.shell_status.is_some() {
            if let Some(error) = &state.error {
                eprintln!("frost: {error}");
            }
            iced::exit()
        } else if state.session.is_some() && state.files_open {
            state.browse(root)
        } else {
            Task::none()
        };
        (state, task)
    }

    fn native_theme(&self) -> iced::Theme {
        let [r, g, b] = self.theme.terminal.background;
        if u32::from(r) + u32::from(g) + u32::from(b) > 384 {
            iced::Theme::Light
        } else {
            iced::Theme::Dark
        }
    }
    fn input_active(&self) -> bool {
        self.focused && self.form.is_none() && !self.child_exited && self.session.is_some()
    }
    fn invalidate_input(&mut self) {
        self.input_epoch = self.input_epoch.wrapping_add(1);
    }
    fn sync_ime(&mut self) {
        let owner = self
            .input_active()
            .then_some(self.session.as_ref())
            .flatten()
            .map(|s| terminal_ime::Owner {
                session: s.id,
                instance: s.ime_identity.clone(),
            });
        if !self.ime.owner_matches(owner.as_ref()) {
            self.keyboard_reports.clear();
        }
        if self.ime.sync(owner) {
            if let Some(s) = &mut self.session {
                s.terminal.preedit_text.clear();
                s.terminal.preedit_selection = None;
            }
        }
    }
    fn retire_gestures(&mut self) {
        for gesture in &mut self.gestures {
            if let Some(previous) = gesture.take().filter(|g| g.report_to_app) {
                if let (Some(s), Some((col, row))) = (&mut self.session, previous.last_cell()) {
                    if let Some(bytes) = s.terminal.get_mouse_release_report(
                        mouse_report_code(
                            super::btn_code(previous.button),
                            self.modifiers.shift(),
                            self.modifiers.alt(),
                            self.modifiers.control(),
                        ),
                        col,
                        row,
                    ) {
                        s.write_pty(&bytes);
                    }
                }
            }
        }
    }
    fn resize(&mut self) {
        self.scroll.borrow_mut().clear();
        self.retire_gestures();
        let (sidebar, vertical) = chrome_with_sizes(
            self.size,
            &self.config.vim9,
            self.files_open,
            self.dock_open,
            self.project_width,
            self.output_height,
        );
        let (cols, rows) = self.metrics.grid_size(
            (self.size.width - sidebar - terminal_view::SCROLLBAR_WIDTH).max(1.0),
            (self.size.height - vertical).max(1.0),
        );
        if let Some(s) = &mut self.session {
            s.terminal.set_viewport_pixel_size(
                (cols as f32 * self.metrics.cell_w).round() as u32,
                (rows as f32 * self.metrics.cell_h).round() as u32,
            );
            if s.terminal.get_dimensions() != (cols, rows) {
                s.terminal.on_resize(cols, rows);
                if let Err(error) = s.pty.resize(cols, rows) {
                    self.error = Some(format!("Cannot resize Vim: {error}"));
                }
            }
            s.refresh();
        }
    }

    pub(super) fn zoom_editor_font(&mut self, step: Option<f32>) {
        let size = Config::clamp_font_size(step.map_or_else(
            || Config::default().font_size,
            |step| self.config.font_size + step,
        ));
        if size == self.config.font_size {
            return;
        }
        // Keep native controls at their existing size. This editor owns a
        // local config copy; zoom never writes the terminal's saved settings.
        self.config.set_content_font_size(size);
        self.metrics = Metrics::with_font(
            self.mono,
            size,
            self.config.line_spacing,
            self.config.padding,
            false,
        );
        self.invalidate_input();
        self.resize();
    }
    fn send(&mut self, command: Vim9Command) {
        let _ = self.try_send(command);
    }
    fn try_send(&mut self, command: Vim9Command) -> Result<(), String> {
        self.scroll.borrow_mut().clear();
        self.invalidate_input();
        self.error = None;
        let result = self
            .editor
            .as_ref()
            .ok_or_else(|| "Vim did not start".to_string())
            .and_then(|editor| editor.send(command).map(|_| ()).map_err(|e| e.to_string()));
        self.error = result.as_ref().err().cloned();
        result
    }
    fn native_frame(&self) -> Option<&vim9::Vim9RenderFrame> {
        let session = self.session.as_ref()?;
        self.render_frame.as_deref().filter(|frame| {
            self.config.vim9.native_buffer
                && self.snapshot.connected
                && session.projection.scroll_offset() == 0
                && !session.terminal.has_text_selection()
                && crate::vim9_buffer::usable(
                    frame,
                    session.projection.row_view().len(),
                    session.projection.row_view().first().map_or(0, <[_]>::len),
                )
        })
    }

    fn refresh_native_input(&mut self) {
        // Frame acknowledgement and request completion must come from the
        // same locked bridge observation; independent reads can lose input.
        let observed = self
            .editor
            .as_ref()
            .map(Vim9Session::input_snapshot)
            .unwrap_or_default();
        if observed.frame.is_none()
            || observed.frame.as_ref().is_some_and(|new| {
                self.render_frame
                    .as_ref()
                    .is_none_or(|old| new.revision >= old.revision)
            })
        {
            self.render_frame = observed.frame.clone();
        }
        let enabled = self.input_active()
            && self
                .session
                .as_ref()
                .is_some_and(|s| s.terminal.preedit_text.is_empty());
        self.scroll.borrow_mut().observe(
            self.native_frame(),
            crate::vim9_buffer::local_metrics(self.metrics),
            enabled,
            |id| observed.command_pending(id),
        );
    }

    fn flush_native_input(&mut self) {
        self.refresh_native_input();
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        let commands = if self
            .native_frame()
            .is_some_and(|frame| matches!(frame.mode.as_str(), "n" | "i"))
        {
            self.scroll.borrow().scroll_commands()
        } else {
            Vec::new()
        };
        for (window, command) in commands {
            match editor.send(command) {
                Ok(id) => self.scroll.borrow_mut().scroll_submitted(window, id),
                Err(error) => {
                    self.scroll.borrow_mut().scroll_failed(window);
                    self.error = Some(error.to_string());
                }
            }
        }
        let command = self.scroll.borrow().pointer_command();
        if let Some(command) = command {
            match editor.send(command) {
                Ok(id) => self.scroll.borrow_mut().pointer_submitted(id),
                Err(error) => {
                    self.scroll.borrow_mut().pointer_failed();
                    self.error = Some(error.to_string());
                }
            }
        }
    }

    pub(super) fn close(&mut self) -> Task<Message> {
        if self.session.is_none() || self.child_exited {
            if let Some(editor) = self.editor.take() {
                editor.revoke();
            }
            self.render_frame = None;
            return if self.embedded {
                Task::none()
            } else {
                iced::exit()
            };
        }
        self.send(Vim9Command::Quit);
        if !self.snapshot.connected {
            self.error = Some("The bridge is disconnected. Vim is still running: save and use :qa inside the editor. This window will not force-kill it.".into());
        }
        Task::none()
    }
    fn form(&mut self, kind: FormKind) -> Task<Message> {
        self.scroll.borrow_mut().clear();
        self.retire_gestures();
        self.invalidate_input();
        self.native_enter.lock().claim_pressed();
        let value = match kind {
            FormKind::QuickOpen => String::new(),
            FormKind::Goto => self.snapshot.line.max(1).to_string(),
            FormKind::Open => format!("{}/", self.directory.display()),
            FormKind::Search => self.search_query.clone(),
            FormKind::Build | FormKind::SaveAndBuild => self.build_command.clone(),
            FormKind::Rename => String::new(),
        };
        self.form = Some(Form::new(kind, value));
        if kind == FormKind::QuickOpen {
            if self.project_index.is_none() {
                self.refresh_index();
            }
            self.refresh_quick_matches(false);
        }
        widget::operate(operation::focusable::focus(Id::new(INPUT_ID)))
    }
    fn search_form_open(&self) -> bool {
        self.form
            .as_ref()
            .is_some_and(|form| form.kind == FormKind::Search)
    }
    fn submit(&mut self, submission: Submission) {
        let Some(mut form) = self.form.take() else {
            return;
        };
        // Ownership is physical, not a timer or an artificial Escape sequence.
        self.native_enter.lock().claim_pressed();
        self.invalidate_input();
        if form.kind == FormKind::QuickOpen
            && (!matches!(submission, Submission::Open)
                || !form.simple_rows.is_empty()
                || vim9::vim9_palette_query(&form.value).is_some())
        {
            self.snapshot = self
                .editor
                .as_ref()
                .map(Vim9Session::snapshot)
                .unwrap_or_else(|| self.snapshot.clone());
            let result = match submission {
                Submission::File(query) => query.command(&self.snapshot),
                Submission::Peek => form.peek_command(&self.snapshot),
                Submission::Open => form.quick_action_command(&self.snapshot),
            }
            .map_err(str::to_owned)
            .and_then(|command| self.try_send(command));
            if let Err(error) = result {
                form.error = Some(error);
                self.form = Some(form);
            }
            return;
        }
        let action = match form.kind {
            FormKind::QuickOpen => {
                let selected = self
                    .quick_matches
                    .get(form.selected)
                    .map(|file| file.path.as_path());
                match quick_open_command(&self.project, &form.value, selected) {
                    Ok(command) => command,
                    Err(error) => {
                        let mut form = form;
                        form.error = Some(error.into());
                        self.form = Some(form);
                        return;
                    }
                }
            }
            FormKind::Goto => match goto_position(&form.value) {
                Ok((line, column)) => Vim9Command::Goto { line, column },
                Err(error) => {
                    let mut form = form;
                    form.error = Some(error.into());
                    self.form = Some(form);
                    return;
                }
            },
            FormKind::Open => {
                if form.value.is_empty() || form.value.contains(['\r', '\n', '\0']) {
                    let mut form = form;
                    form.error = Some("Enter a single-line filename".into());
                    self.form = Some(form);
                    return;
                }
                let path = PathBuf::from(&form.value);
                let path = if path.is_absolute() {
                    path
                } else {
                    self.directory.join(path)
                };
                Vim9Command::Open {
                    path: path.to_string_lossy().into_owned(),
                    line: None,
                    column: None,
                }
            }
            FormKind::Search => {
                self.search_query.clone_from(&form.value);
                self.output_tab = false;
                Vim9Command::SearchWithOptions {
                    query: form.value,
                    options: self.search_options.clone(),
                }
            }
            FormKind::Build | FormKind::SaveAndBuild => {
                self.build_command.clone_from(&form.value);
                self.output_tab = true;
                if form.kind == FormKind::SaveAndBuild {
                    Vim9Command::SaveAndBuild {
                        command: form.value,
                    }
                } else {
                    Vim9Command::Build {
                        command: form.value,
                    }
                }
            }
            FormKind::Rename => Vim9Command::Rename { name: form.value },
        };
        if matches!(
            action,
            Vim9Command::Search { .. }
                | Vim9Command::SearchWithOptions { .. }
                | Vim9Command::Build { .. }
                | Vim9Command::SaveAndBuild { .. }
        ) {
            self.dock_open = true;
            self.resize();
        }
        self.send(action);
    }

    fn refresh_index(&mut self) {
        self.project_index = Some(Vim9ProjectIndex::start(&self.root));
        if let Some(index) = &self.project_index {
            self.project = index.snapshot();
        }
        self.refresh_quick_matches(false);
    }

    fn refresh_quick_matches(&mut self, preserve_selection: bool) {
        let Some(form) = self
            .form
            .as_mut()
            .filter(|form| form.kind == FormKind::QuickOpen)
        else {
            return;
        };
        // The file index is independent of the displayed Vim results.
        // Only a real edit to the input resets their selection.
        if !form.simple_rows.is_empty() {
            self.quick_matches.clear();
            return;
        }
        if vim9::vim9_palette_query(&form.value).is_some() {
            self.quick_matches.clear();
            if !preserve_selection {
                form.selected = 0;
                form.error = None;
            }
            return;
        }
        let selected_path = preserve_selection
            .then(|| {
                self.quick_matches
                    .get(form.selected)
                    .map(|file| file.path.clone())
            })
            .flatten();
        match self.project.quick_open_query(&form.value) {
            Ok(query) => {
                self.quick_matches = if query.current_buffer {
                    Vec::new()
                } else {
                    self.project.matches(&query.file_query, QUICK_MATCH_LIMIT)
                };
                form.error = None;
            }
            Err(error) => {
                self.quick_matches.clear();
                form.error = Some(error.into());
            }
        }
        form.selected = selected_path
            .and_then(|path| self.quick_matches.iter().position(|file| file.path == path))
            .unwrap_or(0);
    }

    fn move_quick_selection(&mut self, delta: isize) {
        if let Some(form) = self
            .form
            .as_mut()
            .filter(|form| form.kind == FormKind::QuickOpen)
        {
            if !form.simple_rows.is_empty() {
                form.simple_scroll = 0.0;
                form.move_simple_selection(delta);
            } else if let Some(query) = vim9::vim9_palette_query(&form.value) {
                let count = vim9::vim9_palette_matches(query, usize::MAX).len();
                form.selected = moved_selection(form.selected, delta, count);
                form.error = None;
            } else {
                form.selected = moved_selection(form.selected, delta, self.quick_matches.len());
                form.error = self
                    .project
                    .quick_open_query(&form.value)
                    .err()
                    .map(str::to_owned);
            }
        }
    }

    fn shortcut(&mut self, shortcut: Shortcut) -> Task<Message> {
        let command = match shortcut {
            Shortcut::Form(kind) => return self.form(kind),
            Shortcut::Save => Vim9Command::Save,
            Shortcut::SaveAll => Vim9Command::SaveAll,
            Shortcut::NextBuffer => Vim9Command::NextBuffer,
            Shortcut::PreviousBuffer => Vim9Command::PreviousBuffer,
            // Resolve current inside Vim, after any earlier queued navigation.
            // The UI snapshot can still identify the previous buffer here.
            Shortcut::CloseCurrentBuffer => Vim9Command::CloseCurrentBuffer,
            Shortcut::NextProblem => Vim9Command::NextDiagnostic,
            Shortcut::PreviousProblem => Vim9Command::PreviousDiagnostic,
            Shortcut::NavigateBack => Vim9Command::NavigateBack,
            Shortcut::NavigateForward => Vim9Command::NavigateForward,
            Shortcut::ToggleFiles => return self.reduce(Message::ToggleFiles),
            Shortcut::ToggleDock => return self.reduce(Message::ToggleDock),
            Shortcut::FontIncrease => {
                self.zoom_editor_font(Some(1.0));
                return Task::none();
            }
            Shortcut::FontDecrease => {
                self.zoom_editor_font(Some(-1.0));
                return Task::none();
            }
            Shortcut::FontReset => {
                self.zoom_editor_font(None);
                return Task::none();
            }
        };
        self.send(command);
        Task::none()
    }

    fn browse(&mut self, path: PathBuf) -> Task<Message> {
        let Some(epoch) = self.scan_epoch.checked_add(1) else {
            return Task::none();
        };
        self.scan_epoch = epoch;
        if self.scan_busy {
            self.queued_scan = Some((epoch, path));
            return Task::none();
        }
        self.scan_task(epoch, path)
    }
    fn scan_task(&mut self, epoch: u64, path: PathBuf) -> Task<Message> {
        self.scan_busy = true;
        let root = self.root.clone();
        Task::perform(
            async move {
                let result = tokio::task::spawn_blocking(move || {
                    let path = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
                    if !path.starts_with(&root) {
                        return Err(
                            "Directory navigation stays inside the project root".to_string()
                        );
                    }
                    let entries = vim9::list_project_directory(&path).map_err(|e| e.to_string())?;
                    Ok((path, entries))
                })
                .await
                .unwrap_or_else(|e| Err(format!("Directory worker failed: {e}")));
                (epoch, result)
            },
            |(epoch, result)| Message::Directory(epoch, result),
        )
    }

    pub(super) fn update(&mut self, message: Message) -> Task<Message> {
        self.sync_ime();
        let task = self.reduce(message);
        self.sync_ime();
        if self.workspace_focus_pending.is_none() {
            let focus = self
                .form
                .as_ref()
                .map_or(vim9::Vim9WorkbenchFocus::Editor, |form| match form.kind {
                    FormKind::Search => vim9::Vim9WorkbenchFocus::Search,
                    FormKind::Build | FormKind::SaveAndBuild => vim9::Vim9WorkbenchFocus::Build,
                    FormKind::QuickOpen | FormKind::Open => vim9::Vim9WorkbenchFocus::Files,
                    _ => vim9::Vim9WorkbenchFocus::Editor,
                });
            let query = self
                .form
                .as_ref()
                .filter(|form| form.kind == FormKind::Search)
                .map_or_else(|| self.search_query.clone(), |form| form.value.clone());
            self.workspace_store.remember(vim9::Vim9WorkspaceState {
                search_query: query,
                search_options: self.search_options.clone(),
                files_visible: self.files_open,
                tools_visible: self.config.vim9.tool_panel,
                output_visible: self.dock_open,
                output_tab: self.output_tab,
                project_width: Some(self.project_width as u16),
                output_height: Some(self.output_height as u16),
                focus,
            });
        }
        task
    }
    fn reduce(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::RenderFrame { entry_id, frame } => {
                let active_entry = self
                    .editor
                    .as_ref()
                    .filter(|editor| editor.is_active())
                    .map(Vim9Session::entry_id);
                if accepts_render_entry(active_entry, entry_id, self.child_exited) {
                    self.render_frame = frame;
                    self.flush_native_input();
                }
            }
            Message::Tick => {
                if let Some(editor) = &self.editor {
                    self.snapshot = editor.snapshot();
                    if !self.snapshot.connected {
                        self.render_subscribed = false;
                        self.render_frame = None;
                        self.scroll.borrow_mut().clear();
                    } else if !self.render_subscribed {
                        self.render_subscribed = editor
                            .send(Vim9Command::SetRender {
                                enabled: self.config.vim9.native_buffer,
                            })
                            .is_ok();
                    }
                }
                if let Some(index) = &self.project_index {
                    let snapshot = index.snapshot();
                    let changed = !std::sync::Arc::ptr_eq(&snapshot.files, &self.project.files);
                    self.project = snapshot;
                    if changed {
                        self.refresh_quick_matches(true);
                    }
                }
                self.flush_native_input();
                self.blink_on = (self.blink_started.elapsed().as_millis() / 500).is_multiple_of(2);
                if self.snapshot.connected
                    && self.snapshot.buffer > 0
                    && self.snapshot.window > 0
                    && !self.snapshot.mode.is_empty()
                {
                    if let Some(focus) = self.workspace_focus_pending.take() {
                        let form = restored_workspace_form(
                            focus,
                            self.config.vim9.tool_panel,
                            self.files_open,
                        );
                        if let Some(form) = form {
                            return self.form(form);
                        }
                    }
                }
            }
            Message::ScrollFrame => self.flush_native_input(),
            Message::Terminal(message) => match *message {
                super::Message::PtyOutput(id, fd, bytes, _) => {
                    if let Some(s) = &mut self.session {
                        if s.id != id || s.master_fd != fd || self.child_exited {
                            return Task::none();
                        }
                        s.terminal.process_batch(&bytes);
                        // IDE commands travel on the authenticated channel, never OSC.
                        // Host clipboard reads/writes remain explicitly user initiated.
                        s.terminal.take_osc52_clipboard_set();
                        while let Some(terminator) = s.terminal.take_osc52_clipboard_query() {
                            s.terminal.respond_osc52_clipboard("", terminator);
                        }
                        for request in s.terminal.take_clipboard_read_requests() {
                            super::service_osc5522_read(
                                &mut s.terminal,
                                &mut s.clipboard_read_in_flight,
                                &mut s.osc5522_pending_refusals,
                                false,
                                true,
                                request.kind,
                            );
                        }
                        s.terminal.pending_notifications.clear();
                        s.terminal.take_completed_commands();
                        s.flush_responses();
                        s.refresh();
                    }
                }
                super::Message::PtyIoError(id, fd, error)
                    if self
                        .session
                        .as_ref()
                        .is_some_and(|s| s.id == id && s.master_fd == fd) =>
                {
                    self.error = Some(error);
                }
                super::Message::PtyExited(id, fd, status)
                    if self
                        .session
                        .as_ref()
                        .is_some_and(|s| s.id == id && s.master_fd == fd) =>
                {
                    if let Some(session) = &self.session {
                        session.pty.freeze_after_exit();
                    }
                    self.child_exited = true;
                    if let Some(completion) = self.completion.take() {
                        completion.finish(status);
                    }
                    if let Some(shell_status) = &self.shell_status {
                        shell_status
                            .store(status.clamp(0, 255), std::sync::atomic::Ordering::Relaxed);
                    }
                    if let Some(editor) = self.editor.take() {
                        editor.revoke();
                    }
                    self.render_frame = None;
                    self.scroll.borrow_mut().clear();
                    self.render_subscribed = false;
                    self.snapshot = Vim9Snapshot::default();
                    self.form = None;
                    self.invalidate_input();
                    if self.embedded {
                        return Task::none();
                    }
                    if status == 0 || self.shell_status.is_some() {
                        return iced::exit();
                    }
                    self.error = Some(format!(
                        "Vim exited with status {status}. The final screen is retained; Close now dismisses the workbench."
                    ));
                }
                _ => {}
            },
            Message::Keyboard(id, event, captured, native_keyboard) => {
                if matches!(event, keyboard::Event::KeyPressed { .. }) {
                    self.scroll.borrow_mut().clear();
                }
                return self.key(id, event, captured, native_keyboard);
            }
            Message::Modifiers(modifiers) => self.set_workspace_modifiers(modifiers),
            Message::Ime(event) => {
                if !self.ime.admit(&event) {
                    return Task::none();
                }
                if let Some(s) = &mut self.session {
                    match event {
                        input_method::Event::Preedit(value, selection) => {
                            if !value.is_empty() || !s.terminal.preedit_text.is_empty() {
                                self.scroll.borrow_mut().clear();
                            }
                            s.terminal.preedit_text = value;
                            s.terminal.preedit_selection = selection;
                        }
                        input_method::Event::Commit(value) => {
                            self.scroll.borrow_mut().clear();
                            self.native_enter.lock().claim_pressed();
                            s.terminal.preedit_text.clear();
                            s.terminal.preedit_selection = None;
                            if !s.write_pty(value.as_bytes()) {
                                self.error = Some("Vim input queue is full".into());
                            }
                        }
                        input_method::Event::Closed => {
                            if !s.terminal.preedit_text.is_empty() {
                                self.scroll.borrow_mut().clear();
                            }
                            s.terminal.preedit_text.clear();
                            s.terminal.preedit_selection = None;
                        }
                        input_method::Event::Opened => {}
                    }
                }
            }
            Message::CancelledCommit => self.ime.retire_cancelled_commit(),
            Message::Focus(focused) => {
                self.scroll.borrow_mut().clear();
                self.retire_gestures();
                self.focused = focused;
                self.invalidate_input();
            }
            Message::WindowResize(_) if self.embedded => {}
            Message::Resize(size) | Message::WindowResize(size) => {
                self.size = size;
                self.resize();
            }
            Message::Close => return self.close(),
            Message::NativeWheel(wheel) => {
                if self.input_active() && self.snapshot.connected {
                    self.invalidate_input();
                    self.refresh_native_input();
                    if let Some(frame) = self.native_frame() {
                        self.scroll.borrow_mut().wheel(
                            frame,
                            crate::vim9_buffer::local_metrics(self.metrics),
                            wheel,
                        );
                    }
                    self.flush_native_input();
                }
            }
            Message::BodyMouse {
                entry_id,
                input,
                snapshot,
            } => {
                if !self.accepts_body_mouse(entry_id) || !self.input_active() {
                    return Task::none();
                }
                let metrics = crate::vim9_buffer::local_metrics(self.metrics);
                if !snapshot.source_current(self.native_frame(), metrics) {
                    self.cancel_body_pointer();
                }
                // A later workspace key release must not reinterpret this
                // event's native eligibility or raw SGR modifier bits.
                let latest_modifiers = std::mem::replace(&mut self.modifiers, snapshot.modifiers());
                let routed = self.scroll.borrow_mut().route_body_mouse(
                    self.native_frame(),
                    metrics,
                    input,
                    snapshot,
                );
                let task = self.reduce(Message::NativeMouse(routed));
                self.modifiers = latest_modifiers;
                return task;
            }
            Message::NativeMouse(input) => match input {
                crate::vim9_buffer::NativeInput::Compatibility(input) => return self.mouse(input),
                crate::vim9_buffer::NativeInput::Completion(command) => self.send(command),
                crate::vim9_buffer::NativeInput::Handled => {
                    self.invalidate_input();
                    self.flush_native_input();
                }
            },
            Message::Command(action) => {
                self.scroll.borrow_mut().clear();
                self.send(action);
            }
            Message::ShowForm(kind) => return self.form(kind),
            Message::FormInput(value) => {
                if let Some(form) = &mut self.form {
                    form.set_input(value, &self.snapshot);
                }
                self.refresh_quick_matches(false);
            }
            Message::QuickWorkbenchSection {
                query,
                previous_query,
            } => {
                let selected = self.form.as_mut().is_some_and(|form| {
                    select_workbench_section(form, &previous_query, &query, &self.snapshot)
                });
                if selected {
                    // A section is a search filter, never an editor command.
                    self.refresh_quick_matches(false);
                    return widget::operate(operation::focusable::focus(Id::new(INPUT_ID)));
                }
            }
            Message::SearchCase(value) => {
                if self.search_form_open() {
                    self.search_options.case = value;
                }
            }
            Message::SearchRegex(value) => {
                if self.search_form_open() {
                    self.search_options.regex = value;
                }
            }
            Message::SearchWholeWord(value) => {
                if self.search_form_open() {
                    self.search_options.whole_word = value;
                }
            }
            Message::SearchGlob(value) => {
                if self.search_form_open() {
                    self.search_options.glob = bounded_input(value);
                }
            }
            Message::SubmitForm => self.submit(Submission::Open),
            Message::RefreshIndex => self.refresh_index(),
            Message::QuickOpenFile { path, query } => {
                // Bind a pointer row to its displayed query as well as its path:
                // a delayed click cannot acquire newly typed coordinates.
                if let Some(form) = self.form.as_ref().filter(|form| {
                    form.kind == FormKind::QuickOpen
                        && form.value == query
                        && form.simple_rows.is_empty()
                        && vim9::vim9_palette_query(&form.value).is_none()
                }) {
                    match quick_open_command(&self.project, &form.value, Some(&path)) {
                        Ok(command) => {
                            self.form = None;
                            self.native_enter.lock().claim_pressed();
                            self.invalidate_input();
                            self.send(command);
                        }
                        Err(error) => {
                            if let Some(form) = &mut self.form {
                                form.error = Some(error.into());
                            }
                        }
                    }
                }
            }
            Message::QuickShortcutPress(item) => {
                if let Some(form) = &mut self.form {
                    form.pressed_shortcut = item;
                }
            }
            Message::QuickQueryPress(item) => {
                if let Some(form) = &mut self.form {
                    form.pressed_query = item;
                }
            }
            Message::QuickPaletteCommand(click) => {
                self.snapshot = self
                    .editor
                    .as_ref()
                    .map(Vim9Session::snapshot)
                    .unwrap_or_else(|| self.snapshot.clone());
                if let Some(action) = self
                    .form
                    .as_mut()
                    .and_then(|form| click.resolve(form, &self.snapshot))
                {
                    let result = action.map_err(str::to_owned).and_then(|command| {
                        self.native_enter.lock().claim_pressed();
                        self.try_send(command)
                    });
                    match result {
                        Ok(()) => {
                            self.form = None;
                        }
                        Err(error) => {
                            if let Some(form) = &mut self.form {
                                form.error = Some(error);
                            }
                        }
                    }
                }
            }
            Message::MoveQuickSelection(delta) => self.move_quick_selection(delta),
            Message::ScrollSimple(picker, delta) => {
                if let Some(form) = &mut self.form {
                    form.scroll_simple(&picker, delta);
                }
            }
            Message::CancelForm => {
                self.form = None;
                self.invalidate_input();
                self.native_enter.lock().claim_pressed();
            }
            Message::Browse(path) => return self.browse(path),
            Message::Directory(epoch, result) => {
                self.scan_busy = false;
                if epoch == self.scan_epoch {
                    match result {
                        Ok((path, entries)) => {
                            self.directory = path;
                            self.entries = entries;
                        }
                        Err(error) => self.error = Some(error),
                    }
                }
                if let Some((next, path)) = self.queued_scan.take() {
                    return self.scan_task(next, path);
                }
            }
            Message::OpenFile(path) => self.send(Vim9Command::Open {
                path: path.to_string_lossy().into_owned(),
                line: None,
                column: None,
            }),
            Message::Pasted(epoch, value) => {
                self.scroll.borrow_mut().clear();
                if epoch != self.input_epoch || !self.input_active() {
                    return Task::none();
                }
                if let (Some(s), Some(value)) = (&mut self.session, value) {
                    let paste = pty_input::encode_prompt_insert(
                        &value,
                        PasteModes {
                            bracketed: s.terminal.is_bracketed_paste_enabled(),
                        },
                        PastePolicy::prompt_insert(UnbracketedMultiline::FirstLineOnly),
                        false,
                    );
                    if !paste.is_empty() && !s.write_pty(&paste.bytes) {
                        self.error = Some("Vim input queue is full; paste was refused".into());
                    } else if paste.risk.truncated_to_first_line {
                        self.error = Some("Only the first line was pasted because Vim has bracketed paste disabled".into());
                    } else if paste.is_empty() && !value.is_empty() {
                        self.error =
                            Some("Paste refused by the terminal input safety policy".into());
                    }
                }
            }
            Message::ToggleFiles => {
                self.files_open = !self.files_open;
                self.resize();
                if self.files_open {
                    return self.browse(self.directory.clone());
                }
            }
            Message::ToggleDock => {
                self.dock_open = !self.dock_open;
                self.resize();
            }
            Message::OutputTab(output) => self.output_tab = output,
            Message::DismissError => {
                self.error = None;
                if let Some(editor) = &self.editor {
                    editor.clear_error();
                }
            }
        }
        Task::none()
    }

    fn key(
        &mut self,
        id: iced::window::Id,
        event: keyboard::Event,
        captured: bool,
        native_keyboard: Option<KeyboardMetadata>,
    ) -> Task<Message> {
        // The focused text input may report a Ctrl chord as captured. Resolve
        // a supported action in the same ordered stream as arrow navigation.
        if let Some(query) = self
            .form
            .as_ref()
            .and_then(|form| form.file_shortcut(&event, &self.snapshot))
        {
            if !self.native_enter.lock().ime_composing() {
                self.submit(Submission::File(query));
            }
            return Task::none();
        }
        if self
            .form
            .as_ref()
            .is_some_and(|form| form.kind == FormKind::QuickOpen)
        {
            if let keyboard::Event::KeyPressed { key, modifiers, .. } = &event {
                if !modifiers.control()
                    && !modifiers.alt()
                    && !modifiers.logo()
                    && !modifiers.shift()
                {
                    let movement = match key {
                        keyboard::Key::Named(keyboard::key::Named::ArrowUp) => Some(-1),
                        keyboard::Key::Named(keyboard::key::Named::ArrowDown) => Some(1),
                        keyboard::Key::Named(keyboard::key::Named::PageUp) => {
                            Some(-(quick_page_rows(self.size.height) as isize))
                        }
                        keyboard::Key::Named(keyboard::key::Named::PageDown) => {
                            Some(quick_page_rows(self.size.height) as isize)
                        }
                        _ => None,
                    };
                    if let Some(delta) = movement {
                        return self.reduce(Message::MoveQuickSelection(delta));
                    }
                }
            }
        }
        if captured {
            if let keyboard::Event::KeyReleased { physical_key, .. } = &event {
                self.keyboard_reports.discard(*physical_key);
            }
            self.native_enter.lock().acknowledge_captured(id, &event);
            if self.form.is_some()
                && matches!(
                    event,
                    keyboard::Event::KeyPressed {
                        key: keyboard::Key::Named(keyboard::key::Named::Escape),
                        ..
                    }
                )
            {
                self.form = None;
                self.invalidate_input();
            }
            return Task::none();
        }
        if self.native_enter.lock().acknowledge(id, &event) {
            if let keyboard::Event::KeyReleased { physical_key, .. } = event {
                self.keyboard_reports.discard(physical_key);
            }
            return Task::none();
        }
        if self.ime.claim_enter(&event) {
            self.native_enter.lock().claim_pressed();
            return Task::none();
        }
        if let keyboard::Event::KeyReleased { physical_key, .. } = &event {
            if self.input_active() {
                if let (Some(metadata), Some(session)) = (native_keyboard, &mut self.session) {
                    if let Some(bytes) =
                        self.keyboard_reports
                            .release(&session.terminal, *physical_key, metadata)
                    {
                        session.write_pty(&bytes);
                    }
                    return Task::none();
                }
            }
            self.keyboard_reports.discard(*physical_key);
            return Task::none();
        }
        let keyboard::Event::KeyPressed {
            key,
            modified_key,
            physical_key,
            location,
            modifiers,
            text: committed,
            repeat,
        } = event
        else {
            return Task::none();
        };
        self.modifiers = modifiers;
        if let Some(form) = &self.form {
            if key == keyboard::Key::Named(keyboard::key::Named::Escape) {
                self.form = None;
                self.invalidate_input();
            } else if form.kind == FormKind::QuickOpen
                && key == keyboard::Key::Named(keyboard::key::Named::Enter)
                && !self.native_enter.lock().ime_composing()
            {
                // Keep keyboard selection and submission in the same event stream.
                // A widget submit can overtake queued subscription navigation.
                if !repeat && (modifiers.is_empty() || modifiers == keyboard::Modifiers::CTRL) {
                    self.submit(if modifiers.control() {
                        Submission::Peek
                    } else {
                        Submission::Open
                    });
                }
            }
            return Task::none();
        }
        if !self.input_active() {
            return Task::none();
        }
        if let Some(shortcut) = native_shortcut(
            &key,
            modifiers,
            diagnostic_shortcuts_enabled(self.dock_open, &self.snapshot.mode),
        ) {
            return self.shortcut(shortcut);
        }
        if modifiers.control() && modifiers.shift() && !modifiers.alt() && !modifiers.logo() {
            if let keyboard::Key::Character(value) = &key {
                match value.to_ascii_lowercase().as_str() {
                    "v" => {
                        let epoch = self.input_epoch;
                        return iced::clipboard::read()
                            .map(move |value| Message::Pasted(epoch, value));
                    }
                    "c" => {
                        if let Some(value) = self
                            .session
                            .as_ref()
                            .and_then(|s| s.terminal.copy_selection())
                        {
                            if !super::block_mode::clipboard_multiline_is_unsafe(&value) {
                                return iced::clipboard::write(value);
                            }
                            self.error = Some(
                                "Selection contains terminal control or visual-spoofing characters"
                                    .into(),
                            );
                        }
                        return Task::none();
                    }
                    _ => {}
                }
            }
        }
        self.invalidate_input();
        if let Some(s) = &mut self.session {
            let prepared = self.keyboard_reports.prepare(
                &s.terminal,
                super::keyboard_reports::Press {
                    key: &key,
                    modified_key: &modified_key,
                    physical: physical_key,
                    location,
                    modifiers,
                    text: committed.as_deref(),
                    repeat,
                },
                native_keyboard,
            );
            if let Some(prepared) = prepared.filter(|key| !key.bytes.is_empty()) {
                let accepted = s.write_pty(&prepared.bytes);
                self.keyboard_reports.admit(prepared, accepted);
                if !accepted {
                    self.error = Some("Vim input queue is full".into());
                }
                s.scroll_to_bottom();
                s.terminal.clear_text_selection();
                s.refresh();
            }
        }
        Task::none()
    }

    fn mouse(&mut self, input: MouseInput) -> Task<Message> {
        if !self.input_active() {
            return Task::none();
        }
        let Some(s) = &mut self.session else {
            return Task::none();
        };
        match input {
            MouseInput::Press {
                col,
                row,
                button,
                shift,
                alt,
                ctrl,
                count,
                app_eligible,
                ..
            } => {
                let app = s.terminal.is_mouse_enabled() && !shift && app_eligible;
                let mut gesture = super::TerminalMouseGesture {
                    session_id: s.id,
                    callback_identity: Some(crate::pixel_mouse::CallbackIdentity {
                        generation: s.terminal.native_wheel_generation(),
                        size: s.measured_pty_size,
                    }),
                    button,
                    report_to_app: app,
                    last_app_position: None,
                    consumed: false,
                };
                if app {
                    if let Some((x, y)) =
                        super::projected_live_grid_cell(&s.terminal, &s.projection, row, col)
                    {
                        if let Some(bytes) = s.terminal.get_mouse_report(
                            mouse_report_code(super::btn_code(button), shift, alt, ctrl),
                            x,
                            y,
                        ) {
                            if s.write_pty(&bytes) {
                                gesture.last_app_position =
                                    Some(crate::pixel_mouse::ReportPosition::Cell(x, y));
                            }
                        }
                    }
                } else {
                    match button {
                        MouseButton::Left => match count {
                            2 => s
                                .terminal
                                .select_word_in_projection(&s.projection, row, col),
                            n if n >= 3 => s.terminal.select_line_in_projection(&s.projection, row),
                            _ => s.terminal.start_selection_in_projection(
                                &s.projection,
                                (row, col),
                                if alt {
                                    terminal::SelectionMode::Block
                                } else {
                                    terminal::SelectionMode::Normal
                                },
                            ),
                        },
                        MouseButton::Middle => {
                            let epoch = self.input_epoch;
                            return iced::clipboard::read_primary()
                                .map(move |value| Message::Pasted(epoch, value));
                        }
                        MouseButton::Right => {}
                    }
                }
                self.gestures[button.slot()] = Some(gesture);
            }
            MouseInput::Drag { col, row, count } => {
                let Some(gesture) = &mut self.gestures[MouseButton::Left.slot()] else {
                    return Task::none();
                };
                if gesture.report_to_app {
                    if s.terminal.is_mouse_motion_enabled() {
                        if let Some((x, y)) =
                            super::projected_live_grid_cell(&s.terminal, &s.projection, row, col)
                        {
                            if let Some(bytes) = s.terminal.get_mouse_report(
                                mouse_report_code(
                                    32,
                                    self.modifiers.shift(),
                                    self.modifiers.alt(),
                                    self.modifiers.control(),
                                ),
                                x,
                                y,
                            ) {
                                if s.write_pty(&bytes) {
                                    gesture.last_app_position =
                                        Some(crate::pixel_mouse::ReportPosition::Cell(x, y));
                                }
                            }
                        }
                    }
                } else {
                    match count {
                        2 => {
                            s.terminal
                                .extend_word_selection_in_projection(&s.projection, row, col)
                        }
                        n if n >= 3 => s
                            .terminal
                            .extend_line_selection_in_projection(&s.projection, row),
                        _ => s
                            .terminal
                            .update_selection_in_projection(&s.projection, (row, col)),
                    }
                }
            }
            MouseInput::Release { col, row, button } => {
                let Some(gesture) = self.gestures[button.slot()].take() else {
                    return Task::none();
                };
                if gesture.report_to_app {
                    let cell =
                        super::projected_live_grid_cell(&s.terminal, &s.projection, row, col)
                            .or(gesture.last_cell());
                    if let Some((x, y)) = cell {
                        if let Some(bytes) = s.terminal.get_mouse_release_report(
                            mouse_report_code(
                                super::btn_code(button),
                                self.modifiers.shift(),
                                self.modifiers.alt(),
                                self.modifiers.control(),
                            ),
                            x,
                            y,
                        ) {
                            s.write_pty(&bytes);
                        }
                    }
                }
            }
            MouseInput::Wheel {
                col,
                row,
                up,
                ctrl,
                shift,
                lines,
                app_eligible,
                ..
            } => {
                if ctrl {
                    let step = if up { 1.0 } else { -1.0 };
                    self.zoom_editor_font(Some(step));
                    return Task::none();
                }
                if s.terminal.is_mouse_enabled() && !shift && app_eligible {
                    if let Some((x, y)) =
                        super::projected_live_grid_cell(&s.terminal, &s.projection, row, col)
                    {
                        for _ in 0..lines.clamp(1, 32) {
                            if let Some(bytes) =
                                s.terminal.get_mouse_report(if up { 64 } else { 65 }, x, y)
                            {
                                s.write_pty(&bytes);
                            }
                        }
                    }
                } else {
                    let step =
                        self.config.scroll_speed.max(1) as isize * lines.clamp(1, 32) as isize;
                    s.scroll(if up { step } else { -step });
                }
            }
            MouseInput::ScrollTo { offset } => s.set_scroll_offset(offset),
            MouseInput::ScrollToExact { offset } => {
                s.set_scroll_offset(offset.max(0.0).floor() as usize)
            }
            MouseInput::AppMotion { .. } => return Task::none(),
        }
        if let Some(s) = &mut self.session {
            s.refresh();
        }
        Task::none()
    }

    pub(super) fn subscription(&self) -> Subscription<Message> {
        let events = iced_winit::futures::event::listen_with_keyboard(
            |event, status, id, native_keyboard| {
                let event = super::keypad_logical_event(
                    event,
                    native_keyboard.and_then(KeyboardMetadata::keypad_num_lock),
                );
                match event {
                    iced::Event::Keyboard(keyboard::Event::ModifiersChanged(value)) => {
                        Some(Message::Modifiers(value))
                    }
                    iced::Event::Keyboard(event) => Some(Message::Keyboard(
                        id,
                        event,
                        status == iced::event::Status::Captured,
                        native_keyboard,
                    )),
                    iced::Event::InputMethod(input_method::Event::Commit(_))
                        if status == iced::event::Status::Captured =>
                    {
                        Some(Message::CancelledCommit)
                    }
                    iced::Event::InputMethod(_) if status == iced::event::Status::Captured => None,
                    iced::Event::InputMethod(event) => Some(Message::Ime(event)),
                    iced::Event::Window(iced::window::Event::Resized(size)) => {
                        Some(Message::WindowResize(size))
                    }
                    iced::Event::Window(iced::window::Event::Focused) => Some(Message::Focus(true)),
                    iced::Event::Window(iced::window::Event::Unfocused) => {
                        Some(Message::Focus(false))
                    }
                    iced::Event::Window(iced::window::Event::CloseRequested) => {
                        Some(Message::Close)
                    }
                    _ => None,
                }
            },
        );
        let mut subscriptions =
            vec![
                iced::time::every(Duration::from_millis(if self.focused { 80 } else { 250 }))
                    .map(|_| Message::Tick),
            ];
        if !self.embedded || self.focused {
            subscriptions.push(events);
        }
        if self.config.vim9.native_buffer {
            if self.focused && self.scroll.borrow().needs_frame() {
                subscriptions.push(iced::window::frames().map(|_| Message::ScrollFrame));
            }
            if let (Some(editor), Some(session)) = (&self.editor, &self.session) {
                subscriptions.push(Subscription::run_with(
                    RenderSubscription {
                        session_id: session.id,
                        editor: editor.clone(),
                    },
                    render_stream,
                ));
            }
        }
        if let Some(s) = self.session.as_ref().filter(|_| !self.child_exited) {
            subscriptions.push(
                super::pty_subscription(s.pty_subscription_key())
                    .map(|message| Message::Terminal(Box::new(message))),
            );
        }
        Subscription::batch(subscriptions)
    }

    fn command_button(&self, label: &'static str, command: Vim9Command) -> Element<'_, Message> {
        button(text(label).size(13))
            .padding([4, 8])
            .on_press_maybe(self.snapshot.connected.then_some(Message::Command(command)))
            .into()
    }
    fn navigation_button(
        &self,
        label: &'static str,
        help: &'static str,
        available: bool,
        command: Vim9Command,
    ) -> Element<'_, Message> {
        tooltip(
            button(text(label).size(14)).padding([4, 8]).on_press_maybe(
                (self.snapshot.connected && available).then_some(Message::Command(command)),
            ),
            text(help).size(12),
            tooltip::Position::Bottom,
        )
        .into()
    }
    fn optional_button(
        &self,
        label: &'static str,
        capability: &str,
        command: Vim9Command,
    ) -> Element<'_, Message> {
        button(text(label).size(13))
            .padding([4, 8])
            .on_press_maybe(
                (self.snapshot.connected
                    && self.snapshot.capabilities.iter().any(|c| c == capability))
                .then_some(Message::Command(command)),
            )
            .into()
    }
    fn strip<'a>(&self, content: Element<'a, Message>, height: f32) -> Element<'a, Message> {
        container(
            scrollable(content).direction(scrollable::Direction::Horizontal(Default::default())),
        )
        .padding([3, 6])
        .height(Length::Fixed(height))
        .width(Length::Fill)
        .into()
    }
    fn terminal_view(&self) -> Element<'_, Message> {
        let modifiers = if self.embedded {
            self.scroll.borrow().event_modifiers()
        } else {
            self.modifiers
        };
        let Some(s) = &self.session else {
            return container(text(self.error.as_deref().unwrap_or("Vim could not be launched. Install Vim 9 with +channel, +job, +timers and +quickfix."))).padding(24).center_x(Length::Fill).center_y(Length::Fill).into();
        };
        let native_frame = self.native_frame();
        let selection = if s.terminal.has_text_selection() {
            (0..s.projection.row_view().len())
                .map(|row| {
                    s.terminal
                        .row_selection_cols_in_projection(&s.projection, row)
                })
                .collect()
        } else {
            Vec::new()
        };
        let terminal = TermWidget::new(
            s.projection.row_view(),
            native_frame
                .filter(|frame| frame.cursor.visible)
                .map(|frame| (frame.cursor.row, frame.cursor.column))
                .unwrap_or(s.cursor),
            s.cursor_visible,
            s.terminal.vt.screen.cursor_shape,
            self.input_active(),
            &self.theme,
            self.metrics,
            self.mono,
            self.cjk,
            self.symbol,
            self.math,
            self.nerd,
            selection,
            s.projection.scroll_offset(),
            s.projection.max_scroll_offset(),
        )
        .interaction_mode(config::TerminalMode::Normal, 0)
        .modifiers(modifiers.shift(), modifiers.alt(), modifiers.control())
        .scrollbar_always(true)
        .app_mouse_full_grid(true)
        .dynamic_palette(s.terminal.palette_overrides())
        .dynamic_defaults(
            s.terminal.foreground_override(),
            s.terminal.background_override(),
            s.terminal.cursor_override(),
        )
        .preedit(
            (self.input_active() && !s.terminal.preedit_text.is_empty()).then(|| {
                (
                    s.terminal.preedit_text.clone(),
                    s.terminal.preedit_selection.clone(),
                )
            }),
        )
        .blink_on(self.blink_on)
        .opacity(1.0)
        .on_mouse(|input| self.body_mouse_message(input));
        crate::vim9_buffer::NativeBuffer::new(
            terminal,
            native_frame.and(self.render_frame.as_ref()),
            self.metrics,
            self.mono,
            self.input_active(),
            self.blink_on,
        )
        .scroll(
            &self.scroll,
            modifiers,
            self.config.vim9.smooth_scroll,
            Message::NativeWheel,
        )
        .on_completion(Message::Command)
        .into()
    }
    fn files(&self) -> Element<'_, Message> {
        let parent = self
            .directory
            .parent()
            .filter(|path| path.starts_with(&self.root))
            .map(Path::to_path_buf);
        let heading = row![
            text("PROJECT").size(13),
            Space::new().width(Length::Fill),
            button(text("Up").size(12)).on_press_maybe(parent.map(Message::Browse)),
            button(text("↻").size(13)).on_press(Message::Browse(self.directory.clone())),
            button(text("×").size(13)).on_press(Message::ToggleFiles)
        ]
        .spacing(4);
        let mut listing = column![
            heading,
            text(visible_label(&self.directory.to_string_lossy())).size(11)
        ]
        .spacing(4);
        if self.scan_busy {
            listing = listing.push(text("Loading…").size(12));
        }
        for entry in &self.entries {
            let action = if entry.is_dir {
                Message::Browse(entry.path.clone())
            } else {
                Message::OpenFile(entry.path.clone())
            };
            let name = format!(
                "{} {}",
                if entry.is_dir { "+" } else { " " },
                visible_label(&entry.name)
            );
            listing = listing.push(
                button(text(name).size(13))
                    .width(Length::Fill)
                    .padding([3, 5])
                    .style(button::text)
                    .on_press(action),
            );
        }
        if self.entries.len() >= 1024 {
            listing = listing.push(text("Directory listing capped at 1,024 entries").size(11));
        }
        container(scrollable(listing))
            .padding(8)
            .width(Length::Fixed(
                self.project_width.min((self.size.width - 400.0).max(120.0)),
            ))
            .height(Length::Fill)
            .into()
    }
    fn dock(&self) -> Element<'_, Message> {
        let tabs = row![
            button(
                text(format!(
                    "Problems ({}){}",
                    self.snapshot.diagnostics.len(),
                    if self.snapshot.diagnostics_truncated {
                        "+"
                    } else {
                        ""
                    }
                ))
                .size(12)
            )
            .on_press(Message::OutputTab(false)),
            button(text("Build output").size(12)).on_press(Message::OutputTab(true)),
            Space::new().width(Length::Fill),
            button(text("×").size(13)).on_press(Message::ToggleDock)
        ]
        .spacing(5);
        let mut contents = column![].spacing(3);
        if let Some(error) = self.error.as_deref().or(self.snapshot.error.as_deref()) {
            contents = contents.push(
                row![
                    text(visible_label(error)).size(12),
                    button(text("Dismiss").size(12)).on_press(Message::DismissError)
                ]
                .spacing(8),
            );
        }
        if self.output_tab {
            let build = &self.snapshot.build;
            contents = contents.push(
                text(format!(
                    "{}  {}",
                    if build.running && build.cancelled {
                        "Stopping…".to_owned()
                    } else if build.running {
                        "Running".to_owned()
                    } else if build.cancelled {
                        "Cancelled".to_owned()
                    } else {
                        build
                            .exit_code
                            .map(|v| format!("Exit {v}"))
                            .unwrap_or_else(|| "No build yet".into())
                    },
                    visible_label(&build.command)
                ))
                .size(12),
            );
            if build.truncated > 0 {
                contents = contents
                    .push(text(format!("{} output lines omitted", build.truncated)).size(11));
            }
            for line in &build.output {
                contents = contents.push(
                    text(visible_label(line))
                        .font(iced::Font::MONOSPACE)
                        .size(12),
                );
            }
        } else {
            let search = &self.snapshot.search;
            let search_state = search_feedback_state(search);
            if search_state == SearchFeedbackState::Running {
                contents = contents.push(
                    row![
                        text(if search.cancelled {
                            "Stopping project search…"
                        } else {
                            "Searching project…"
                        })
                        .size(12),
                        button(text("Stop search").size(12)).on_press_maybe(
                            (self.snapshot.connected && !search.cancelled)
                                .then_some(Message::Command(Vim9Command::CancelSearch))
                        ),
                    ]
                    .spacing(8),
                );
            } else if !search.query.is_empty() {
                contents = contents.push(
                    text(format!(
                        "Last project search{}: {} · {} collected, {} omitted",
                        if search_state == SearchFeedbackState::Cancelled {
                            " (cancelled; previous quickfix kept)".to_owned()
                        } else if search_state == SearchFeedbackState::Failed {
                            format!(" ({})", search_failure_detail(search.exit_code))
                        } else {
                            String::new()
                        },
                        visible_label(&search.query),
                        search.count,
                        search.truncated
                    ))
                    .size(12),
                );
            }
            if !search.query.is_empty() {
                contents = contents.push(
                    text(format!(
                        "Last search options: {}",
                        search_options_summary(&search.options)
                    ))
                    .size(11),
                );
            }
            let quickfix = &self.snapshot.quickfix;
            if !quickfix.title.is_empty() || quickfix.count > 0 {
                contents = contents.push(
                    text(format!(
                        "Vim quickfix · {} · {} / {} · {}",
                        visible_label(&quickfix.source),
                        quickfix.index,
                        quickfix.count,
                        visible_label(&quickfix.title)
                    ))
                    .size(12),
                );
            }
            let no_search_matches = search_has_no_matches(&self.snapshot);
            if no_search_matches {
                contents = contents.push(
                    text(format!(
                        "No matches for “{}”.",
                        visible_label(&search.query)
                    ))
                    .size(12),
                );
            }
            for issue in &self.snapshot.diagnostics {
                let (kind, color) = diagnostic_kind(&issue.kind);
                let title = format!(
                    "{}:{}:{}  {}",
                    diagnostic_path(&issue.filename, &self.root),
                    issue.line,
                    issue.column,
                    visible_label(&issue.text)
                );
                let action =
                    (!issue.filename.is_empty()).then_some(Message::Command(Vim9Command::Open {
                        path: issue.filename.clone(),
                        line: Some(issue.line.max(1)),
                        column: Some(issue.column.max(1)),
                    }));
                contents = contents.push(tooltip(
                    button(row![text(kind).size(12).color(color), text(title).size(12)].spacing(8))
                        .padding([3, 5])
                        .style(button::text)
                        .on_press_maybe(action),
                    container(text(diagnostic_detail(issue)).size(12)).max_width(760),
                    tooltip::Position::Bottom,
                ));
            }
            for error in &self.snapshot.search.errors {
                contents = contents.push(text(visible_label(error)).size(12));
            }
            if self.snapshot.diagnostics.is_empty() && !no_search_matches {
                contents = contents.push(
                    text("No diagnostics. Build or search to populate Vim quickfix.").size(12),
                );
            }
        }
        container(column![tabs, scrollable(contents).height(Length::Fill)].spacing(5))
            .padding([5, 8])
            .height(Length::Fixed(
                self.output_height.min((self.size.height - 320.0).max(80.0)),
            ))
            .width(Length::Fill)
            .into()
    }
    fn view(&self) -> Element<'_, Message> {
        let mut body = column![];
        if self.config.vim9.toolbar {
            let header = row![
                text("FROST / VIM9").size(15),
                self.navigation_button(
                    "←",
                    "Back to previous location (Alt+Left)",
                    self.snapshot.navigation.can_go_back,
                    Vim9Command::NavigateBack,
                ),
                self.navigation_button(
                    "→",
                    "Forward to next location (Alt+Right)",
                    self.snapshot.navigation.can_go_forward,
                    Vim9Command::NavigateForward,
                ),
                button(text("Quick open…").size(13))
                    .on_press(Message::ShowForm(FormKind::QuickOpen)),
                button(text("Files").size(13)).on_press(Message::ToggleFiles),
                button(text("Open…").size(13)).on_press(Message::ShowForm(FormKind::Open)),
                self.command_button("Save", Vim9Command::Save),
                self.command_button("Save all", Vim9Command::SaveAll),
                button(text("Search…").size(13)).on_press(Message::ShowForm(FormKind::Search)),
                button(text("Build…").size(13)).on_press(Message::ShowForm(FormKind::Build)),
                button(text("Save + build…").size(13)).on_press_maybe(
                    (!self.snapshot.build.running)
                        .then_some(Message::ShowForm(FormKind::SaveAndBuild))
                ),
                button(text("Stop build").size(13)).on_press_maybe(
                    (self.snapshot.connected && self.snapshot.build.running)
                        .then_some(Message::Command(Vim9Command::CancelBuild))
                ),
                button(text("Problems / output").size(13)).on_press(Message::ToggleDock),
                button(text("Close").size(13)).on_press(Message::Close)
            ]
            .spacing(5)
            .align_y(iced::Alignment::Center);
            let tools = row![
                button(text("Go to…").size(13)).on_press(Message::ShowForm(FormKind::Goto)),
                self.command_button("Vertical split", Vim9Command::Split { vertical: true }),
                self.command_button("Horizontal split", Vim9Command::Split { vertical: false }),
                self.optional_button("Definition", "definition", Vim9Command::Definition),
                self.optional_button("Hover", "hover", Vim9Command::Hover),
                self.optional_button("References", "references", Vim9Command::References),
                button(text("Rename…").size(13))
                    .padding([4, 8])
                    .on_press_maybe(
                        (self.snapshot.connected
                            && self.snapshot.capabilities.iter().any(|c| c == "rename"))
                        .then_some(Message::ShowForm(FormKind::Rename))
                    ),
                self.optional_button("Format", "format", Vim9Command::Format),
                self.command_button("Previous problem ⇧F8", Vim9Command::PreviousDiagnostic),
                self.command_button("Next problem F8", Vim9Command::NextDiagnostic),
                text("Vim owns editing, mappings and undo").size(12)
            ]
            .spacing(5)
            .align_y(iced::Alignment::Center);
            body = body
                .push(self.strip(header.into(), HEADER))
                .push(self.strip(tools.into(), TOOLS));
        }
        if self.config.vim9.buffer_tabs {
            let mut buffers = row![].spacing(4);
            let labels = crate::vim9_buffer_labels::vim9_buffer_labels(&self.snapshot.buffers);
            for (buffer, name) in self.snapshot.buffers.iter().zip(&labels) {
                let label = format!(
                    "{}{}{}",
                    if buffer.current { "> " } else { "" },
                    visible_label(name),
                    if buffer.modified { " *" } else { "" }
                );
                let tab = button(text(label).size(12))
                    .on_press_maybe(
                        self.snapshot
                            .connected
                            .then_some(Message::Command(Vim9Command::Buffer { buffer: buffer.id })),
                    )
                    .style(if buffer.current {
                        button::primary
                    } else {
                        button::secondary
                    });
                let close =
                    button(text("×").size(12)).padding([4, 5]).on_press_maybe(
                        self.snapshot.connected.then_some(Message::Command(
                            Vim9Command::CloseBuffer { buffer: buffer.id },
                        )),
                    );
                let tab_group = row![
                    tooltip(
                        tab,
                        text(format!(
                            "{}\nMiddle-click to close (keeps unsaved changes)",
                            visible_label(&buffer.name)
                        )),
                        tooltip::Position::Bottom
                    ),
                    tooltip(
                        close,
                        text("Close buffer (refuses unsaved changes)"),
                        tooltip::Position::Bottom
                    )
                ]
                .spacing(1);
                let tab_group = mouse_area(tab_group);
                let tab_group = if self.snapshot.connected {
                    tab_group.on_middle_press(Message::Command(Vim9Command::CloseBuffer {
                        buffer: buffer.id,
                    }))
                } else {
                    tab_group
                };
                buffers = buffers.push(tab_group);
            }
            if self.snapshot.buffers_truncated {
                buffers = buffers.push(text("More buffers in :ls").size(12));
            }
            body = body.push(self.strip(buffers.into(), BUFFERS));
        }
        let (side, _) = chrome_with_sizes(
            self.size,
            &self.config.vim9,
            self.files_open,
            self.dock_open,
            self.project_width,
            self.output_height,
        );
        let mut middle = row![];
        if side > 0.0 {
            middle = middle.push(self.files());
        }
        middle = middle.push(
            container(self.terminal_view())
                .width(Length::Fill)
                .height(Length::Fill),
        );
        body = body.push(middle.height(Length::Fill));
        if self.dock_open && self.size.height >= 580.0 {
            body = body.push(self.dock());
        }
        if self.config.vim9.status_bar {
            let state = if self.child_exited {
                "EXITED"
            } else if self.snapshot.connected && self.snapshot.waiting_for_input {
                "WAITING FOR VIM INPUT"
            } else if self.snapshot.connected {
                "CONNECTED"
            } else {
                "BRIDGE OFFLINE"
            };
            let render_state = if !self.config.vim9.native_buffer {
                "Compatible view (configured)".to_owned()
            } else {
                self.render_frame
                    .as_ref()
                    .map(|frame| {
                        if frame.supported {
                            "GUI buffer · RGB".to_owned()
                        } else {
                            format!("Compatible view: {}", frame.fallback_reason)
                        }
                    })
                    .unwrap_or_else(|| "Connecting GUI buffer".to_owned())
            };
            let status = format!(
                "{state} | {render_state} | {} | {}{} | {}:{} / {} | {} · {} | {} split(s) | {} pending{}",
                visible_label(&self.snapshot.mode),
                visible_label(&self.snapshot.file),
                if self.snapshot.modified { " *" } else { "" },
                self.snapshot.line,
                self.snapshot.column,
                self.snapshot.line_count,
                visible_label(&self.snapshot.filetype),
                visible_label(&self.snapshot.encoding),
                self.snapshot.window_count,
                self.snapshot.pending,
                if self.error.is_some() || self.snapshot.error.is_some() {
                    " | Error: open Problems / output"
                } else {
                    ""
                }
            );
            let workbench = self.snapshot.workbench.status_text();
            let status = if workbench.is_empty() {
                status
            } else {
                format!("{status} | {}", visible_label(&workbench))
            };
            let status = self
                .error
                .as_deref()
                .or(self.snapshot.error.as_deref())
                .map(|error| format!("Error: {} · {}", visible_label(error), status))
                .unwrap_or(status);
            body = body.push(
                container(text(status).size(12).wrapping(text::Wrapping::None))
                    .padding([4, 8])
                    .height(Length::Fixed(STATUS))
                    .width(Length::Fill)
                    .clip(true),
            );
        }
        let mut base: Element<'_, Message> = container(body)
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
        // Failures must remain discoverable when all persistent chrome is off.
        // This transient overlay does not take rows from Vim's viewport.
        if !self.config.vim9.status_bar {
            if let Some(error) = self.error.as_deref().or(self.snapshot.error.as_deref()) {
                let notice = container(
                    row![
                        text(visible_label(error)).size(12),
                        button(text("Dismiss").size(12)).on_press(Message::DismissError),
                    ]
                    .spacing(8)
                    .align_y(iced::Alignment::Center),
                )
                .padding(8)
                .style(container::rounded_box);
                base = stack![
                    base,
                    container(notice)
                        .align_bottom(Length::Fill)
                        .center_x(Length::Fill)
                        .padding(8),
                ]
                .into();
            }
        }
        let Some(form) = &self.form else {
            return base;
        };
        let quick = form.kind == FormKind::QuickOpen;
        let palette_query = quick
            .then(|| vim9::vim9_palette_query(&form.value))
            .flatten();
        let command_mode = palette_query.is_some();
        let simple_query = form.simple_rows.get(form.selected);
        let simple_results = form.simple_rows.len() > 1;
        let simple_reason = simple_query.and_then(|query| query.unavailable_reason(&self.snapshot));
        // Match identities depend only on the query. Availability always uses
        // this render's snapshot, including changes while the picker is idle.
        let palette_matches = palette_query
            .map(|query| vim9::vim9_palette_matches(query, usize::MAX))
            .unwrap_or_default();
        let field = text_input(
            if command_mode {
                "Search commands"
            } else {
                form.kind.label()
            },
            &form.value,
        )
        .id(INPUT_ID)
        .on_input(Message::FormInput)
        .on_submit_maybe((!quick).then_some(Message::SubmitForm))
        .size(15)
        .padding(8);
        let mut dialog_body = column![
            text(if command_mode {
                "Commands"
            } else if simple_results {
                simple_result_scope(&form.value)
            } else {
                form.kind.label()
            }).size(20),
            text(if command_mode {
                "↑ / ↓ selects; Enter runs; Esc returns to Vim. Unavailable commands show their reason."
            } else if simple_results {
                "↑ ↓ / PgUp PgDn / scroll to select · Enter jumps · Last row opens the full picker"
            } else if simple_query.is_some() {
                "Enter opens the Simple picker · Esc returns to Vim · ./ searches literal files"
            } else {
                form.kind.help()
            }).size(13),
        ]
        .spacing(10);
        // Keep the input at a stable widget-tree position while provider
        // metadata, selected-section details and command results change.
        // Otherwise typing away a provider prefix recreates the field and
        // loses focus after its first character.
        dialog_body = dialog_body.push(field);
        if quick {
            if form.value.is_empty() && Vim9SimpleQuery::supported(&self.snapshot) {
                dialog_body = dialog_body.push(text(simple_picker_help(&self.snapshot)).size(12));
            }
            let context = self.snapshot.workbench.status_text();
            if !context.is_empty() {
                dialog_body = dialog_body.push(text(visible_label(&context)).size(12));
            }
            let mut shortcuts = WorkbenchShortcut::available(form, &self.snapshot).peekable();
            if shortcuts.peek().is_some() {
                let mut strip = row![].spacing(6);
                for (item, label) in shortcuts {
                    strip = strip.push(tooltip(
                        mouse_area(container(text(label).size(13)).padding([5, 10]).style(
                            if form.pressed_shortcut == Some(item) {
                                container::secondary
                            } else {
                                container::primary
                            },
                        ))
                        .interaction(iced::mouse::Interaction::Pointer)
                        .on_press(Message::QuickShortcutPress(Some(item)))
                        .on_exit(Message::QuickShortcutPress(None))
                        .on_release(Message::QuickPaletteCommand(PaletteClick::Shortcut(item))),
                        container(text(item.action.title()).size(12))
                            .padding(8)
                            .style(container::rounded_box),
                        tooltip::Position::Bottom,
                    ));
                }
                dialog_body = dialog_body.push(strip.wrap());
            }
            let sections = self.snapshot.workbench.sections();
            if !sections.is_empty() && !form.value.starts_with(['[', '@']) {
                let mut filters = row![].spacing(6);
                let mut detail = None;
                for section in sections {
                    let active = section.matches_query(&form.value);
                    if active {
                        detail = Some(visible_label(&section.summary));
                    }
                    filters = filters.push(tooltip(
                        button(text(section.title).size(13))
                            .padding([5, 10])
                            .style(if active {
                                button::primary
                            } else {
                                button::secondary
                            })
                            .on_press(Message::QuickWorkbenchSection {
                                query: section.query.to_owned(),
                                previous_query: form.value.clone(),
                            }),
                        container(text(visible_label(&section.summary)).size(12))
                            .padding(8)
                            .style(container::rounded_box),
                        tooltip::Position::Bottom,
                    ));
                }
                dialog_body = dialog_body.push(filters.wrap());
                if let Some(detail) = detail {
                    dialog_body = dialog_body.push(text(detail).size(12));
                }
            }
        }
        if let Some(error) = &form.error {
            dialog_body = dialog_body.push(
                text(visible_label(error))
                    .size(12)
                    .color(iced::Color::from_rgb8(226, 129, 114)),
            );
        }
        let quick_query = (quick && !command_mode && form.simple_rows.is_empty())
            .then(|| self.project.quick_open_query(&form.value));
        let current_buffer = quick_query
            .as_ref()
            .is_some_and(|query| query.as_ref().is_ok_and(|query| query.current_buffer));
        let quick_valid = command_mode || quick_query.as_ref().is_some_and(Result::is_ok);
        if let Some(Ok(query)) = &quick_query {
            if let Some((line, column)) = query.location {
                let target = if query.current_buffer {
                    "Current buffer"
                } else {
                    "Selected file"
                };
                dialog_body = dialog_body.push(
                    text(format!(
                        "{target} · line {line}{}",
                        column
                            .map(|column| format!(" · byte column {column}"))
                            .unwrap_or_default()
                    ))
                    .size(13),
                );
            }
        }
        if form.kind == FormKind::Search {
            let mut cases = row![text("Case:").size(13)]
                .spacing(6)
                .align_y(iced::Alignment::Center);
            for (label, case) in [
                ("Smart", Vim9SearchCase::Smart),
                ("Match", Vim9SearchCase::Sensitive),
                ("Ignore", Vim9SearchCase::Ignore),
            ] {
                cases = cases.push(
                    button(text(label).size(13))
                        .style(if self.search_options.case == case {
                            button::primary
                        } else {
                            button::secondary
                        })
                        .on_press(Message::SearchCase(case)),
                );
            }
            dialog_body = dialog_body
                .push(cases)
                .push(
                    row![
                        checkbox(self.search_options.regex)
                            .label("Regular expression")
                            .text_size(13)
                            .on_toggle(Message::SearchRegex),
                        checkbox(self.search_options.whole_word)
                            .label("Whole word")
                            .text_size(13)
                            .on_toggle(Message::SearchWholeWord),
                    ]
                    .spacing(20),
                )
                .push(
                    text_input("Files: one glob, e.g. *.rs or src/**", &self.search_options.glob)
                        .on_input(Message::SearchGlob)
                        .on_submit(Message::SubmitForm)
                        .size(13)
                        .padding(8),
                )
                .push(
                    text("Smart case matches case only when the query contains uppercase. An empty file glob searches all eligible files; spaces belong to the glob.")
                        .size(12),
                );
        }
        if !form.simple_rows.is_empty() {
            let mut results = column![].spacing(4);
            let rows = quick_page_rows(self.size.height);
            for index in quick_window(form.selected, form.simple_rows.len(), rows) {
                let query = &form.simple_rows[index];
                let selected = index == form.selected;
                let reason = query.unavailable_reason(&self.snapshot);
                let title = safe_label(&query.title(), None);
                let label = if query.is_direct() {
                    title.clone()
                } else {
                    format!("Open picker · {title}")
                };
                let label = if reason.is_some() {
                    format!("{}Unavailable · {label}", if selected { "› " } else { "" })
                } else {
                    label
                };
                results = results.push(tooltip(
                    simple_picker_button(query, reason.is_none(), selected, Length::Fill, label),
                    container(text(reason.map_or(title, str::to_owned)).size(12))
                        .max_width(600)
                        .padding(8)
                        .style(container::rounded_box),
                    tooltip::Position::Bottom,
                ));
            }
            dialog_body =
                if let Some(picker) = form.simple_rows.last().filter(|_| simple_results).cloned() {
                    dialog_body.push(
                        mouse_area(results)
                            .on_scroll(move |delta| Message::ScrollSimple(picker.clone(), delta)),
                    )
                } else {
                    dialog_body.push(results)
                };
            if let Some(reason) =
                simple_reason.filter(|reason| Some(*reason) != form.error.as_deref())
            {
                dialog_body = dialog_body.push(text(reason).size(12));
            }
        } else if command_mode {
            dialog_body = dialog_body.push(
                text(format!(
                    "{} matching commands · remove > to find files",
                    palette_matches.len()
                ))
                .size(12),
            );
            let rows = quick_page_rows(self.size.height);
            for index in quick_window(form.selected, palette_matches.len(), rows) {
                let command = palette_matches[index];
                let reason = form.command_reason(command, &self.snapshot);
                let mut heading = row![
                    text(command.title()).size(14),
                    Space::new().width(Length::Fill),
                ]
                .spacing(8)
                .align_y(iced::Alignment::Center);
                if !command.shortcut().is_empty() {
                    heading = heading.push(text(command.shortcut()).size(12));
                }
                let mut details = column![heading].spacing(2);
                if let Some(reason) = reason {
                    details = details.push(text(reason).size(12));
                }
                dialog_body = dialog_body.push(
                    button(details)
                        .width(Length::Fill)
                        .padding([5, 8])
                        .style(if index == form.selected {
                            button::primary
                        } else {
                            button::text
                        })
                        .on_press_maybe(reason.is_none().then_some(Message::QuickPaletteCommand(
                            PaletteClick::Result {
                                command,
                                query: form.value.clone(),
                            },
                        ))),
                );
            }
            if palette_matches.is_empty() {
                dialog_body =
                    dialog_body.push(text("No matching commands. Try fewer letters.").size(13));
            }
        }
        if quick && !command_mode && !current_buffer && quick_valid {
            let index_state = if self.project.scanning {
                "Indexing project files…".to_string()
            } else {
                format!(
                    "{} files indexed · showing {} matches{}",
                    self.project.files.len(),
                    self.quick_matches.len(),
                    if self.project.truncated {
                        " · index limit reached"
                    } else {
                        ""
                    }
                )
            };
            dialog_body = dialog_body.push(
                row![
                    text(index_state).size(12),
                    Space::new().width(Length::Fill),
                    button(text("Refresh").size(12))
                        .on_press_maybe((!self.project.scanning).then_some(Message::RefreshIndex)),
                ]
                .spacing(6)
                .align_y(iced::Alignment::Center),
            );
            if let Some(error) = &self.project.error {
                dialog_body = dialog_body.push(text(visible_label(error)).size(12));
            }
            let rows = quick_page_rows(self.size.height);
            for index in quick_window(form.selected, self.quick_matches.len(), rows) {
                let file = &self.quick_matches[index];
                let name = file
                    .path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(&file.relative);
                dialog_body = dialog_body.push(
                    button(
                        column![
                            text(visible_label(name))
                                .size(14)
                                .wrapping(text::Wrapping::None),
                            text(visible_label(&file.relative))
                                .size(11)
                                .wrapping(text::Wrapping::None),
                        ]
                        .spacing(1),
                    )
                    .width(Length::Fill)
                    .padding([5, 8])
                    .style(if index == form.selected {
                        button::primary
                    } else {
                        button::text
                    })
                    .on_press(Message::QuickOpenFile {
                        path: file.path.clone(),
                        query: form.value.clone(),
                    }),
                );
            }
            if self.quick_matches.is_empty() && !self.project.scanning {
                dialog_body = dialog_body.push(
                    text("No matching files. Try fewer letters or use Open… for an explicit path.")
                        .size(13),
                );
            }
        }
        let confirm = if let Some(query) = simple_query {
            simple_picker_button(
                query,
                simple_reason.is_none(),
                true,
                Length::Shrink,
                if query.is_direct() {
                    "Jump"
                } else {
                    "Open picker"
                }
                .into(),
            )
        } else {
            button(if command_mode {
                "Run"
            } else if current_buffer {
                "Go"
            } else if quick {
                "Open"
            } else {
                "Apply"
            })
            .on_press_maybe(
                (!quick
                    || if command_mode {
                        palette_matches.get(form.selected).is_some_and(|command| {
                            form.command_reason(*command, &self.snapshot).is_none()
                        })
                    } else {
                        quick_valid && (current_buffer || !self.quick_matches.is_empty())
                    })
                .then_some(Message::SubmitForm),
            )
            .into()
        };
        let mut actions = row![confirm].spacing(8);
        if let Some(preview) = simple_query.and_then(|item| item.peek(&self.snapshot)) {
            actions = actions.push(simple_picker_button(
                &preview,
                true,
                false,
                Length::Shrink,
                "Preview · Ctrl+Enter".into(),
            ));
        }
        // Each button carries the observed item, including its opaque identity.
        if let Some(item) = simple_query {
            let mut context = row![].spacing(8);
            let supported = item.file_actions(&self.snapshot);
            for action in &supported {
                if let Some(query) = item.file_action(*action, &self.snapshot) {
                    context = context.push(simple_picker_button(
                        &query,
                        true,
                        false,
                        Length::Shrink,
                        format!(
                            "{} · Ctrl+{}",
                            action.label(),
                            action.key().to_ascii_uppercase()
                        ),
                    ));
                }
            }
            if !supported.is_empty() {
                dialog_body = dialog_body.push(context.wrap());
            }
        }
        actions = actions.push(button("Cancel").on_press(Message::CancelForm));
        if form.kind == FormKind::Search {
            actions = actions.push(
                button("Stop search").on_press_maybe(
                    (self.snapshot.connected
                        && self.snapshot.search.running
                        && !self.snapshot.search.cancelled)
                        .then_some(Message::Command(Vim9Command::CancelSearch)),
                ),
            );
        }
        if quick && !current_buffer && (quick_valid || simple_results) {
            let count = if simple_results {
                form.simple_rows.len()
            } else if command_mode {
                palette_matches.len()
            } else {
                self.quick_matches.len()
            };
            actions = actions
                .push(Space::new().width(Length::Fill))
                .push(button("↑").on_press(Message::MoveQuickSelection(-1)))
                .push(button("↓").on_press(Message::MoveQuickSelection(1)))
                .push(
                    text(format!(
                        "{} / {}",
                        if count == 0 { 0 } else { form.selected + 1 },
                        count
                    ))
                    .size(12),
                );
        }
        dialog_body = dialog_body.push(actions);
        let dialog = container(scrollable(dialog_body).height(Length::Shrink))
            .padding(20)
            .max_height((self.size.height - 32.0).max(1.0))
            .width(Length::Fixed(
                (self.size.width - 32.0).clamp(1.0, if quick { 680.0 } else { 580.0 }),
            ))
            .style(container::rounded_box);
        let scrim = mouse_area(
            container(Space::new())
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .on_press(Message::CancelForm);
        stack![
            base,
            Element::from(scrim),
            container(dialog)
                .center_x(Length::Fill)
                .center_y(Length::Fill)
        ]
        .into()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn selected_file_actions_reject_replaced_results() {
        let mut state: Vim9Snapshot = serde_json::from_value(serde_json::json!({
            "connected":true,"mode":"n","file":"/src/test.py","root":"/src",
            "window":1001,"buffer":4,"line":1,"column":1,"changedtick":5,"line_count":24,
            "capabilities":["simple_quick_query","simple_quick_query_v3","simple_inspector",
                "simple_file_results","simple_file_items","simple_file_peek","simple_file_actions"],
            "file_items":[{"label":"test_login","kind":"test","line":14,"column":1,
                "fingerprint":"a".repeat(64),"actions":["run","debug"]}]
        }))
        .unwrap();
        let rows = Vim9SimpleQuery::parse("[test", &state)
            .unwrap()
            .rows(&state, 9);
        let action = rows[0]
            .file_action(jterm_core::vim9::Vim9FileAction::Run, &state)
            .unwrap();
        assert_eq!(
            serde_json::to_value(action.command(&state).unwrap()).unwrap()["action"],
            "workbench_file_action"
        );
        state.file_items = std::sync::Arc::from([]);
        assert!(action.command(&state).is_err());
    }

    #[test]
    fn source_preview_is_bound_to_the_displayed_item_and_optional_protocol() {
        let mut state: Vim9Snapshot = serde_json::from_value(serde_json::json!({
            "connected": true, "mode":"n", "file":"/src/test.py", "root":"/src",
            "window":1001, "buffer":4, "line":1, "column":2, "changedtick":5, "line_count":24,
            "capabilities":["simple_quick_query","simple_quick_query_v3","simple_inspector",
                "simple_file_results","simple_file_items","simple_file_peek"],
            "file_items":[{"label":"test_login","detail":"test failed","kind":"test",
                "line":14,"column":5,"fingerprint":"a".repeat(64)}]
        }))
        .unwrap();
        let query = Vim9SimpleQuery::parse("[test", &state).unwrap();
        let rows = query.rows(&state, 9);
        assert_eq!(rows.len(), 2);
        assert!(rows[1].peek(&state).is_none());
        let preview = rows[0].peek(&state).unwrap();
        let mut form = Form::new(FormKind::QuickOpen, String::new());
        form.set_input("[test".into(), &state);
        assert_eq!(
            serde_json::to_value(form.peek_command(&state).unwrap()).unwrap()["action"],
            "workbench_peek"
        );
        form.pressed_query = Some(rows[0].clone());
        assert!(PaletteClick::Simple(preview.clone())
            .resolve(&mut form, &state)
            .is_none());
        form.pressed_query = Some(preview.clone());
        let click = PaletteClick::Simple(preview.clone())
            .resolve(&mut form, &state)
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::to_value(click).unwrap()["action"],
            "workbench_peek"
        );
        form.set_input(">save".into(), &state);
        assert!(form.peek_command(&state).is_err());
        let wire = serde_json::to_value(preview.command(&state).unwrap()).unwrap();
        assert_eq!(wire["action"], "workbench_peek");
        assert_eq!(wire["file_item"]["fingerprint"], "a".repeat(64));
        state.capabilities.retain(|id| id != "simple_file_peek");
        assert!(preview.command(&state).is_err());
        assert!(rows[0].peek(&state).is_none());
        assert!(rows[0].command(&state).is_ok());
    }

    #[test]
    fn file_inspector_scope_and_help_are_explicit() {
        assert_eq!(simple_result_scope("[test login"), "File inspector");
        assert_eq!(simple_result_scope("@login"), "Document symbols");
        assert!(!simple_picker_help(&Vim9Snapshot::default()).contains("[ file inspector"));
    }

    use super::*;
    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }
    #[test]
    fn launch_contract_preserves_plain_terminal_and_literal_paths() {
        assert_eq!(target_from_args(&[]).unwrap(), None);
        assert_eq!(
            target_from_args(&args(&[
                "--no-restore",
                "-d",
                ".",
                "-e",
                "vim",
                "--",
                "--ide"
            ]))
            .unwrap(),
            None
        );
        assert_eq!(
            target_from_args(&args(&["--terminal", "--", "--ide"])).unwrap(),
            None
        );
        assert_eq!(
            target_from_args(&args(&["--ide"])).unwrap(),
            Some(PathBuf::from("."))
        );
        assert_eq!(
            target_from_args(&args(&["--ide", "a path|with $syntax.rs"])).unwrap(),
            Some(PathBuf::from("a path|with $syntax.rs"))
        );
        assert_eq!(
            target_from_args(&args(&["--ide", "--", "-file"])).unwrap(),
            Some(PathBuf::from("-file"))
        );
        for values in [
            vec!["--ide", "a", "b"],
            vec!["--ide", "--execute", "sh"],
            vec!["--mode", "block", "--ide"],
        ] {
            assert!(target_from_args(&args(&values)).is_err());
        }
    }
    #[test]
    fn chrome_reserves_only_visible_panels_and_keeps_small_windows_usable() {
        let minimal = vim9::Vim9UiConfig::default();
        assert_eq!(
            chrome(Size::new(480.0, 320.0), &minimal, false, false),
            (0.0, 0.0)
        );
        assert_eq!(
            chrome(Size::new(1000.0, 700.0), &minimal, false, false),
            (0.0, 0.0)
        );
        // An explicitly revealed panel reserves only its own area.
        assert_eq!(
            chrome(Size::new(1000.0, 700.0), &minimal, true, false),
            (250.0, 0.0)
        );
        assert_eq!(
            chrome(Size::new(1000.0, 700.0), &minimal, false, true),
            (0.0, 200.0)
        );
        assert_eq!(
            chrome(Size::new(480.0, 320.0), &minimal, true, true),
            (0.0, 0.0)
        );

        let workbench = vim9::Vim9UiConfig {
            toolbar: true,
            buffer_tabs: true,
            status_bar: true,
            ..Default::default()
        };
        assert_eq!(
            chrome(Size::new(480.0, 320.0), &workbench, true, true),
            (0.0, 136.0)
        );
        assert_eq!(
            chrome(Size::new(1000.0, 700.0), &workbench, true, true),
            (250.0, 336.0)
        );
        assert_eq!(
            chrome(Size::new(1000.0, 700.0), &workbench, false, false),
            (0.0, 136.0)
        );
        let tabs_only = vim9::Vim9UiConfig {
            buffer_tabs: true,
            ..Default::default()
        };
        assert_eq!(
            chrome(Size::new(1000.0, 700.0), &tabs_only, false, false),
            (0.0, 34.0)
        );
    }
    #[test]
    fn labels_cannot_hide_controls_and_inputs_keep_utf8_boundaries() {
        assert_eq!(visible_label("文件.rs"), "文件.rs");
        assert_eq!(visible_label("a\x1b\u{202e}b"), "a\\u{1b}\\u{202e}b");
        let text = bounded_input("界".repeat(MAX_INPUT));
        assert!(text.len() <= MAX_INPUT);
        assert!(text.ends_with('界'));
    }
    #[test]
    fn diagnostic_labels_preserve_severity_paths_and_complete_details() {
        let root = Path::new("/project");
        assert_eq!(diagnostic_path("/project/src/main.rs", root), "src/main.rs");
        assert_eq!(
            diagnostic_path("/project-peer/main.rs", root),
            "/project-peer/main.rs"
        );
        assert_eq!(diagnostic_path("relative.rs", root), "relative.rs");
        assert_eq!(diagnostic_kind("e").0, "E · Error");
        assert_eq!(diagnostic_kind("W").0, "W · Warning");
        assert_eq!(diagnostic_kind("I").0, "I · Information");
        assert_eq!(diagnostic_kind("").0, "• Problem");
        assert_ne!(diagnostic_kind("E").1, diagnostic_kind("W").1);
        let issue = vim9::Vim9Diagnostic {
            filename: "/project/src/main.rs".into(),
            line: 42,
            column: 8,
            text: format!("{}\x1b\u{202e}end", "界".repeat(300)),
            kind: "E".into(),
        };
        assert!(visible_label(&issue.text).ends_with('…'));
        let detail = diagnostic_detail(&issue);
        assert!(detail.starts_with("/project/src/main.rs:42:8\n"));
        assert!(detail.ends_with("\\u{1b}\\u{202e}end"));
        assert_eq!(detail.matches('界').count(), 300);
    }
    #[test]
    fn search_errors_with_successful_exit_do_not_claim_previous_results_were_kept() {
        for exit_code in [0, 1] {
            assert_eq!(
                search_failure_detail(exit_code),
                "reported errors; results may be incomplete"
            );
        }
        for exit_code in [-1, 2] {
            assert_eq!(
                search_failure_detail(exit_code),
                "failed; previous quickfix kept"
            );
        }
    }

    #[test]
    fn search_feedback_prioritizes_running_cancelled_and_reported_errors() {
        let mut search = vim9::Vim9Search::default();
        for exit_code in [0, 1] {
            search.exit_code = exit_code;
            assert_eq!(
                search_feedback_state(&search),
                SearchFeedbackState::Completed
            );
            search
                .errors
                .push("ripgrep output could not be read".into());
            assert_eq!(search_feedback_state(&search), SearchFeedbackState::Failed);
            search.cancelled = true;
            assert_eq!(
                search_feedback_state(&search),
                SearchFeedbackState::Cancelled
            );
            search.running = true;
            assert_eq!(search_feedback_state(&search), SearchFeedbackState::Running);
            search.running = false;
            search.cancelled = false;
            search.errors.clear();
        }
        for exit_code in [-1, 2] {
            search.exit_code = exit_code;
            assert_eq!(search_feedback_state(&search), SearchFeedbackState::Failed);
        }
    }

    #[test]
    fn empty_search_feedback_tracks_only_its_current_quickfix() {
        let mut snapshot = Vim9Snapshot::default();
        snapshot.search.query = "missing symbol".into();
        snapshot.search.exit_code = 1;
        snapshot.quickfix.source = "search".into();
        snapshot.quickfix.title = "Search: missing symbol".into();
        assert!(search_has_no_matches(&snapshot));
        // A location-list/LSP problem may coexist with this empty quickfix.
        snapshot.diagnostics.push(vim9::Vim9Diagnostic {
            filename: "main.rs".into(),
            line: 3,
            column: 1,
            text: "still visible".into(),
            kind: "W".into(),
        });
        assert!(search_has_no_matches(&snapshot));
        snapshot.quickfix.source = "build".into();
        assert!(!search_has_no_matches(&snapshot));
        snapshot.quickfix.source = "search".into();
        snapshot.quickfix.title = "Search: older query".into();
        assert!(!search_has_no_matches(&snapshot));
        snapshot.quickfix.title = "Search: missing symbol".into();
        snapshot.search.cancelled = true;
        assert!(!search_has_no_matches(&snapshot));
        snapshot.search.cancelled = false;
        snapshot.search.running = true;
        assert!(!search_has_no_matches(&snapshot));
    }
    #[test]
    fn goto_validates_coordinates_and_never_accepts_ex_commands() {
        assert_eq!(goto_position("42"), Ok((42, None)));
        assert_eq!(goto_position(" 42 : 8 "), Ok((42, Some(8))));
        for invalid in [
            "",
            "0",
            "-1",
            "+2",
            "2:",
            ":2",
            "2:0",
            "2:3:4",
            "２",
            "1|quit",
            "4294967296",
            "999999999999999999999999999999",
        ] {
            assert!(goto_position(invalid).is_err(), "accepted {invalid:?}");
        }
    }
    #[test]
    fn editor_font_shortcuts_work_without_optional_panels() {
        use keyboard::{Key, Modifiers};
        for (key, modifiers, expected) in [
            ("=", Modifiers::CTRL, Shortcut::FontIncrease),
            (
                "=",
                Modifiers::CTRL | Modifiers::SHIFT,
                Shortcut::FontIncrease,
            ),
            ("+", Modifiers::CTRL, Shortcut::FontIncrease),
            (
                "+",
                Modifiers::CTRL | Modifiers::SHIFT,
                Shortcut::FontIncrease,
            ),
            ("-", Modifiers::CTRL, Shortcut::FontDecrease),
            ("0", Modifiers::CTRL, Shortcut::FontReset),
        ] {
            assert_eq!(
                native_shortcut(&Key::Character(key.into()), modifiers, false),
                Some(expected)
            );
        }
        for modifiers in [
            Modifiers::empty(),
            Modifiers::ALT,
            Modifiers::CTRL | Modifiers::ALT,
            Modifiers::CTRL | Modifiers::LOGO,
        ] {
            for key in ["=", "+", "-", "0"] {
                assert_eq!(
                    native_shortcut(&Key::Character(key.into()), modifiers, false),
                    None
                );
            }
        }
        for key in ["-", "0"] {
            assert_eq!(
                native_shortcut(
                    &Key::Character(key.into()),
                    Modifiers::CTRL | Modifiers::SHIFT,
                    false
                ),
                None
            );
        }
    }

    #[test]
    fn native_shortcuts_leave_vim_control_navigation_available() {
        use keyboard::{key::Named, Key, Modifiers};
        let chord = Modifiers::CTRL | Modifiers::SHIFT;
        let native_shortcut = |key: &Key, modifiers| super::native_shortcut(key, modifiers, true);
        assert_eq!(
            native_shortcut(&Key::Character("P".into()), chord),
            Some(Shortcut::Form(FormKind::QuickOpen))
        );
        assert_eq!(
            native_shortcut(&Key::Character("g".into()), chord),
            Some(Shortcut::Form(FormKind::Goto))
        );
        assert_eq!(
            native_shortcut(&Key::Character("e".into()), chord),
            Some(Shortcut::ToggleFiles)
        );
        assert_eq!(
            native_shortcut(&Key::Character("j".into()), chord),
            Some(Shortcut::ToggleDock)
        );
        assert_eq!(
            native_shortcut(&Key::Character("s".into()), Modifiers::CTRL),
            Some(Shortcut::Save)
        );
        assert_eq!(
            native_shortcut(&Key::Named(Named::F8), Modifiers::SHIFT),
            Some(Shortcut::PreviousProblem)
        );
        assert_eq!(
            native_shortcut(&Key::Named(Named::F8), Modifiers::empty()),
            Some(Shortcut::NextProblem)
        );
        assert_eq!(
            native_shortcut(&Key::Named(Named::PageDown), chord),
            Some(Shortcut::NextBuffer)
        );
        assert_eq!(
            native_shortcut(&Key::Named(Named::ArrowLeft), Modifiers::ALT),
            Some(Shortcut::NavigateBack)
        );
        assert_eq!(
            native_shortcut(&Key::Named(Named::ArrowRight), Modifiers::ALT),
            Some(Shortcut::NavigateForward)
        );
        for modifiers in [
            Modifiers::CTRL,
            Modifiers::empty(),
            Modifiers::ALT | Modifiers::CTRL,
            Modifiers::ALT | Modifiers::SHIFT,
            Modifiers::ALT | Modifiers::LOGO,
        ] {
            for direction in [Named::ArrowLeft, Named::ArrowRight] {
                assert_eq!(native_shortcut(&Key::Named(direction), modifiers), None);
            }
        }
        for key in ["p", "o", "w", "g", "f", "b", "e", "j"] {
            assert_eq!(
                native_shortcut(&Key::Character(key.into()), Modifiers::CTRL),
                None
            );
        }
        assert_eq!(
            native_shortcut(&Key::Character("p".into()), chord | Modifiers::ALT),
            None
        );
        assert_eq!(
            native_shortcut(&Key::Character("p".into()), chord | Modifiers::LOGO),
            None
        );
        assert_eq!(
            native_shortcut(&Key::Named(Named::F8), Modifiers::CTRL),
            None
        );
    }
    #[test]
    fn diagnostic_keys_belong_to_vim_while_the_tool_dock_is_hidden() {
        use keyboard::{key::Named, Key, Modifiers};
        for modifiers in [Modifiers::empty(), Modifiers::SHIFT] {
            assert_eq!(
                native_shortcut(&Key::Named(Named::F8), modifiers, false),
                None
            );
            assert!(native_shortcut(&Key::Named(Named::F8), modifiers, true).is_some());
        }
        assert_eq!(
            native_shortcut(&Key::Named(Named::F5), Modifiers::empty(), false),
            None
        );
        assert_eq!(
            native_shortcut(&Key::Character("s".into()), Modifiers::CTRL, false),
            Some(Shortcut::Save)
        );
        assert_eq!(
            native_shortcut(
                &Key::Character("j".into()),
                Modifiers::CTRL | Modifiers::SHIFT,
                false
            ),
            Some(Shortcut::ToggleDock)
        );
    }

    #[test]
    fn quick_open_locations_validate_pointer_targets_and_current_buffer_navigation() {
        let project = Vim9ProjectSnapshot {
            files: std::sync::Arc::new(
                ["src/main.rs", "src/other.rs", "notes:42"]
                    .into_iter()
                    .map(|relative| Vim9ProjectFile {
                        path: PathBuf::from("/project").join(relative),
                        relative: relative.to_owned(),
                    })
                    .collect(),
            ),
            ..Default::default()
        };
        let main = Path::new("/project/src/main.rs");
        assert!(
            matches!(quick_open_command(&project, "main:42:8", Some(main)), Ok(Vim9Command::Open { path, line: Some(42), column: Some(8) }) if path == main.to_str().unwrap())
        );
        assert!(
            quick_open_command(&project, "other:7", Some(main)).is_err(),
            "a stale clicked row opened after the query changed"
        );
        assert!(quick_open_command(&project, "main:0", Some(main)).is_err());
        assert!(
            matches!(quick_open_command(&project, "notes:42", Some(Path::new("/project/notes:42"))), Ok(Vim9Command::Open { path, line: None, column: None }) if path == "/project/notes:42")
        );
        let unavailable_index = Vim9ProjectSnapshot {
            scanning: true,
            error: Some("index unavailable".into()),
            ..Default::default()
        };
        assert!(matches!(
            quick_open_command(&unavailable_index, ":19:3", None),
            Ok(Vim9Command::Goto {
                line: 19,
                column: Some(3)
            })
        ));
        assert!(quick_open_command(&unavailable_index, "main:19", Some(main)).is_err());
    }

    #[test]
    fn quick_page_step_matches_the_visible_result_window() {
        assert_eq!(quick_page_rows(320.0), 1);
        assert_eq!(quick_page_rows(500.0), 5);
        assert_eq!(quick_page_rows(1000.0), 8);
        assert_eq!(quick_page_rows(0.0), 1);
    }

    #[test]
    fn quick_open_navigation_stays_visible_and_empty_lists_are_safe() {
        assert_eq!(moved_selection(0, -1, 0), 0);
        assert_eq!(moved_selection(0, -1, 80), 0);
        assert_eq!(moved_selection(79, 1, 80), 79);
        assert_eq!(moved_selection(4, 8, 80), 12);
        for count in 1..=QUICK_MATCH_LIMIT {
            for selected in 0..count {
                for rows in 1..=QUICK_VISIBLE_ROWS {
                    let range = quick_window(selected, count, rows);
                    assert!(range.contains(&selected));
                    assert!(range.end <= count);
                    assert!(range.len() <= rows);
                }
            }
        }
        assert!(quick_window(0, 0, 8).is_empty());
        let query = bounded_quick_query("界".repeat(MAX_QUICK_QUERY + 1), MAX_QUICK_QUERY);
        assert_eq!(query.chars().count(), MAX_QUICK_QUERY);
        assert_eq!(query, "界".repeat(MAX_QUICK_QUERY));
        let name = format!("{}文件.rs", "目录/".repeat(30));
        let project = Vim9ProjectSnapshot {
            files: std::sync::Arc::new(vec![Vim9ProjectFile {
                path: PathBuf::from("/project").join(&name),
                relative: name.clone(),
            }]),
            ..Default::default()
        };
        let location = bounded_quick_query(format!("{name}:42:8"), MAX_QUICK_QUERY);
        assert!(
            matches!(
                quick_open_command(&project, &location, Some(&project.files[0].path)),
                Ok(Vim9Command::Open {
                    line: Some(42),
                    column: Some(8),
                    ..
                })
            ),
            "a valid Unicode path must not truncate the destination by UTF-8 byte count"
        );
    }

    #[test]
    fn palette_activation_uses_the_current_filter_and_editor_capabilities() {
        let mut snapshot = Vim9Snapshot {
            connected: true,
            mode: "n".into(),
            ..Default::default()
        };
        let mut form = Form::new(FormKind::QuickOpen, String::new());
        form.set_input(">vertical split".into(), &snapshot);
        assert!(matches!(
            form.quick_action_command(&snapshot),
            Ok(Vim9Command::Split { vertical: true })
        ));
        // Filtering in the same event batch must replace the selected action,
        // even when Enter arrives before the new list has been painted.
        form.set_input(">format".into(), &snapshot);
        assert!(form.quick_action_command(&snapshot).is_err());
        snapshot.capabilities.push("format".into());
        assert!(matches!(
            form.quick_action_command(&snapshot),
            Ok(Vim9Command::Format)
        ));
        snapshot.capabilities.clear();
        assert!(form.quick_action_command(&snapshot).is_err());
        for query in [">:!touch /tmp/palette", "main:42"] {
            form.set_input(query.into(), &snapshot);
            assert!(form.quick_action_command(&snapshot).is_err());
        }
    }

    #[test]
    fn palette_click_binds_query_and_identity_without_requiring_a_file_index() {
        let snapshot = Vim9Snapshot {
            connected: true,
            mode: "n".into(),
            ..Default::default()
        };
        let form = Form::new(FormKind::QuickOpen, ">save all".into());
        assert!(
            quick_palette_click(&form, ">save", Vim9PaletteCommand::SaveAll, &snapshot).is_none(),
            "a stale row must not acquire a newly typed filter"
        );
        assert!(matches!(
            quick_palette_click(&form, ">save all", Vim9PaletteCommand::SaveAll, &snapshot),
            Some(Ok(Vim9Command::SaveAll))
        ));
        assert!(quick_palette_click(
            &form,
            ">save all",
            Vim9PaletteCommand::SplitVertical,
            &snapshot
        )
        .unwrap()
        .is_err());
        let project = Vim9ProjectSnapshot {
            scanning: true,
            error: Some("index unavailable".into()),
            ..Default::default()
        };
        assert!(matches!(
            quick_open_command(&project, ":19:3", None),
            Ok(Vim9Command::Goto {
                line: 19,
                column: Some(3)
            })
        ));
        assert!(vim9::vim9_palette_query("./>literal.rs").is_none());
    }

    #[test]
    fn simple_picker_clicks_and_enter_share_the_original_query_and_source() {
        let source = Vim9Snapshot {
            connected: true,
            mode: "n".into(),
            buffer: 3,
            window: 1001,
            changedtick: 7,
            line: 4,
            column: 8,
            capabilities: vec!["simple_quick_query".into()],
            ..Default::default()
        };
        let mut picker = Form::new(FormKind::QuickOpen, String::new());
        let mut extended = source.clone();
        extended.capabilities.push("simple_quick_query_v2".into());
        assert!(!simple_picker_help(&source).contains("$ commits"));
        assert!(simple_picker_help(&extended).contains("$ commits"));
        picker.set_input("$fix".into(), &extended);
        assert!(matches!(
            picker.quick_action_command(&extended),
            Ok(Vim9Command::WorkbenchQuery { .. })
        ));
        assert!(picker.quick_action_command(&source).is_err());
        picker.selected = 8;
        picker.set_input("@main".into(), &source);
        assert_eq!(picker.selected, 0);
        let item = picker.simple_rows[picker.selected].clone();
        assert_eq!(item.title(), "Document symbols · main");
        for change in [
            |s: &mut Vim9Snapshot| s.column += 1,
            |s: &mut Vim9Snapshot| s.changedtick += 1,
            |s: &mut Vim9Snapshot| s.capabilities.clear(),
        ] {
            let mut stale = source.clone();
            change(&mut stale);
            picker.set_input("@main".into(), &stale);
            assert_eq!(picker.simple_rows.get(picker.selected), Some(&item));
            picker.pressed_query = Some(item.clone());
            assert!(PaletteClick::Simple(item.clone())
                .resolve(&mut picker, &stale)
                .unwrap()
                .is_err());
            assert!(picker.quick_action_command(&stale).is_err());
        }
        picker.pressed_query = Some(item.clone());
        picker.set_input(format!("!{}", "界".repeat(MAX_QUICK_QUERY - 1)), &source);
        assert!(PaletteClick::Simple(item)
            .resolve(&mut picker, &source)
            .is_none());
        let query = picker.simple_rows[picker.selected].clone();
        picker.pressed_query = Some(query.clone());
        for command in [
            PaletteClick::Simple(query)
                .resolve(&mut picker, &source)
                .unwrap(),
            picker.quick_action_command(&source),
        ] {
            assert_eq!(
                serde_json::to_value(command.unwrap()).unwrap(),
                serde_json::json!({"action":"workbench_query","query":picker.value,"window":1001,"buffer":3,"changedtick":7,"line":4,"column":8})
            );
        }
        picker.set_input(format!("!{}", "界".repeat(MAX_QUICK_QUERY)), &source);
        assert!(!picker.simple_rows.is_empty());
        assert!(picker.quick_action_command(&source).is_err());
        // Recent Save All commands can change the first match for >save.
        picker.set_input(">save current buffer".into(), &source);
        assert!(matches!(
            picker.quick_action_command(&source),
            Ok(Vim9Command::Save)
        ));
        for input in ["./@main", "main:42:8", ":12", "~/src/main.rs"] {
            picker.set_input(input.into(), &source);
            assert!(picker.simple_rows.is_empty());
        }
        picker.set_input("@main".into(), &Vim9Snapshot::default());
        assert!(picker.simple_rows.is_empty());
    }

    fn simple_results_source() -> Vim9Snapshot {
        Vim9Snapshot {
            connected: true,
            mode: "n".into(),
            buffer: 3,
            window: 1001,
            changedtick: 7,
            line: 4,
            column: 8,
            file: "/project/main.rs".into(),
            capabilities: vec![
                "simple_quick_query".into(),
                "simple_buffers".into(),
                "simple_problems".into(),
            ],
            buffers: (10..21)
                .map(|id| vim9::Vim9Buffer {
                    id,
                    name: format!("/project/config{id}.rs"),
                    ..Default::default()
                })
                .collect(),
            diagnostics: [2, 6]
                .map(|line| vim9::Vim9Diagnostic {
                    filename: "/project/main.rs".into(),
                    line,
                    column: 4,
                    text: format!("error on line {line}"),
                    kind: "E".into(),
                })
                .into(),
            ..Default::default()
        }
    }

    #[test]
    fn quickfix_selection_stays_bound_to_the_displayed_list() {
        let mut source = simple_results_source();
        source.root = "/project".into();
        source.capabilities.extend([
            "simple_quick_query_v2".into(),
            "simple_finder_quickfix".into(),
        ]);
        source.quickfix = jterm_core::vim9::Vim9Quickfix {
            list_id: 9,
            changedtick: 3,
            count: 1,
            index: 1,
            items: vec![jterm_core::vim9::Vim9QuickfixItem {
                index: 1,
                file: "/project/other.rs".into(),
                line: 12,
                column: 3,
                text: "failed assertion".into(),
                kind: "E".into(),
                fingerprint: "a".repeat(64),
            }],
            ..Default::default()
        };
        assert!(!simple_picker_help(&source).contains("&text"));
        source.capabilities.push("simple_quickfix_results".into());
        assert!(simple_picker_help(&source).contains("&text"));
        let mut picker = Form::new(FormKind::QuickOpen, String::new());
        picker.set_input("&failed".into(), &source);
        assert_eq!(simple_result_scope(&picker.value), "Quickfix results");
        assert_eq!(picker.simple_rows.len(), 2);
        assert!(picker.simple_rows[0].is_direct());
        assert!(!picker.simple_rows[1].is_direct());
        assert!(matches!(
            picker.quick_action_command(&source),
            Ok(Vim9Command::WorkbenchPick { .. })
        ));
        let painted = picker.simple_rows.clone();
        source.quickfix.changedtick += 1;
        picker.set_input("&failed".into(), &source);
        picker.pressed_query = Some(painted[0].clone());
        assert!(PaletteClick::Simple(painted[0].clone())
            .resolve(&mut picker, &source)
            .unwrap()
            .is_err());
        assert_eq!(picker.simple_rows, painted);
        assert!(picker.quick_action_command(&source).is_err());
        picker.move_simple_selection(1);
        assert!(matches!(
            picker.quick_action_command(&source),
            Ok(Vim9Command::WorkbenchQuery { .. })
        ));
    }

    #[test]
    fn debug_menu_does_not_retarget_a_new_stop_on_the_same_source_line() {
        let mut source = simple_results_source();
        let mut picker = Form::new(FormKind::QuickOpen, String::new());
        source.capabilities.push("simple_debug_next".into());
        source.workbench.debug_epoch = 17;
        assert!(simple_picker_help(&source).contains(">debug"));
        picker.set_input(">debug next".into(), &source);
        assert!(matches!(
            picker.quick_action_command(&source),
            Ok(Vim9Command::WorkbenchDebug {
                debug_epoch: 17,
                ..
            })
        ));
        source.workbench.debug_epoch += 1;
        picker.set_input(">debug next".into(), &source);
        assert!(picker.quick_action_command(&source).is_err());
    }

    #[test]
    fn tests_filter_dispatches_only_available_workbench_actions() {
        let mut source = simple_results_source();
        let mut picker = Form::new(FormKind::QuickOpen, String::new());
        picker.set_input(">tests".into(), &source);
        let commands = vim9::vim9_palette_matches("tests", usize::MAX);
        let has_setup = Vim9WorkbenchAction::ALL
            .iter()
            .any(|action| action.capability() == "simple_test_setup");
        assert_eq!(commands.len(), if has_setup { 8 } else { 7 });
        for (index, command) in commands.into_iter().enumerate() {
            let Vim9PaletteCommand::Workbench(action) = command else {
                panic!("unexpected test command");
            };
            assert!(action.capability().starts_with("simple_test_"));
            picker.selected = index;
            source.capabilities = vec!["simple_quick_query".into(), action.capability().into()];
            assert!(simple_picker_help(&source).contains(">tests"));
            let result = picker.quick_action_command(&source).unwrap();
            assert_eq!(
                serde_json::to_value(result).unwrap()["command"],
                action.capability()
            );
            let mut moved = source.clone();
            moved.line += 1;
            picker.set_input(">tests".into(), &moved);
            assert!(picker.command_reason(command, &moved).is_some());
            assert!(picker.quick_action_command(&moved).is_err());
            assert!(quick_palette_click(&picker, ">tests", command, &moved)
                .unwrap()
                .is_err());
            source.capabilities.retain(|id| id != action.capability());
            assert!(!simple_picker_help(&source).contains(">tests"));
            assert!(picker.quick_action_command(&source).is_err());
        }
    }

    #[test]
    fn simple_buffer_selection_survives_reordering_and_never_opens_a_replacement() {
        let mut source = simple_results_source();
        let mut picker = Form::new(FormKind::QuickOpen, String::new());
        picker.set_input("%config".into(), &source);
        assert_eq!(picker.simple_rows.len(), 9);
        assert!(picker.simple_rows[..8]
            .iter()
            .all(Vim9SimpleQuery::is_direct));
        assert!(!picker.simple_rows[8].is_direct());
        assert!(matches!(
            picker.quick_action_command(&source),
            Ok(Vim9Command::WorkbenchPick { .. })
        ));
        picker.move_simple_selection(1);
        let selected = picker.simple_rows[1].clone();
        let original = serde_json::to_value(selected.command(&source).unwrap()).unwrap();
        source.buffers.reverse();
        picker.set_input("%config".into(), &source);
        assert_eq!(picker.selected, 1);
        assert_eq!(
            serde_json::to_value(picker.quick_action_command(&source).unwrap()).unwrap(),
            original
        );
        picker.pressed_query = Some(selected.clone());
        for target in &mut source.buffers {
            target.modified = true;
        }
        assert!(PaletteClick::Simple(selected)
            .resolve(&mut picker, &source)
            .unwrap()
            .is_err());
        assert!(picker.quick_action_command(&source).is_err());
        assert_eq!(picker.selected, 1);

        picker.move_simple_selection(8);
        assert_eq!(picker.selected, 8);
        assert!(quick_window(picker.selected, picker.simple_rows.len(), 3).contains(&8));
        assert!(matches!(
            picker.quick_action_command(&source),
            Ok(Vim9Command::WorkbenchQuery { query, .. }) if query == "%config"
        ));
        picker.move_simple_selection(-1);
        assert!(picker.quick_action_command(&source).is_err());
        picker.selected = 9;
        assert!(picker.quick_action_command(&source).is_err());
    }

    #[test]
    fn simple_diagnostics_bind_clicks_and_fractional_wheel_navigation_to_painted_rows() {
        use iced::mouse::ScrollDelta;
        let mut source = simple_results_source();
        let mut picker = Form::new(FormKind::QuickOpen, String::new());
        picker.set_input("=error".into(), &source);
        assert_eq!(picker.simple_rows.len(), 3);
        let second = picker.simple_rows[1].clone();
        picker.pressed_query = Some(picker.simple_rows[0].clone());
        assert!(PaletteClick::Simple(second.clone())
            .resolve(&mut picker, &source)
            .is_none());
        picker.pressed_query = Some(second.clone());
        let clicked = PaletteClick::Simple(second.clone())
            .resolve(&mut picker, &source)
            .unwrap()
            .unwrap();
        assert!(matches!(clicked, Vim9Command::WorkbenchPick { .. }));
        assert_eq!(picker.selected, 0);
        picker.pressed_query = Some(picker.simple_rows[0].clone());
        let half_row = ScrollDelta::Pixels { x: 0.0, y: -16.0 };
        let painted = picker.simple_rows.last().unwrap().clone();
        picker.scroll_simple(&painted, half_row);
        assert_eq!(picker.selected, 0);
        picker.scroll_simple(&painted, half_row);
        assert_eq!(picker.selected, 1);
        assert!(picker.pressed_query.is_none());
        assert_eq!(
            serde_json::to_value(picker.quick_action_command(&source).unwrap()).unwrap(),
            serde_json::to_value(clicked).unwrap()
        );
        picker.scroll_simple(&painted, ScrollDelta::Lines { x: 0.0, y: 1.0 });
        assert_eq!(picker.selected, 0);
        picker.move_simple_selection(1);
        picker.pressed_query = Some(second.clone());
        source.diagnostics.clear();
        assert!(PaletteClick::Simple(second.clone())
            .resolve(&mut picker, &source)
            .unwrap()
            .is_err());
        assert!(picker.quick_action_command(&source).is_err());
        picker.pressed_query = Some(second.clone());
        for query in ["=", "%", "=error", "%missing"] {
            picker.set_input(query.into(), &source);
            assert_eq!(picker.selected, 0);
            assert_eq!(picker.simple_rows.len(), 1);
            assert!(!picker.simple_rows[0].is_direct());
        }
        assert!(PaletteClick::Simple(second)
            .resolve(&mut picker, &source)
            .is_none());
    }

    #[test]
    fn simple_wheel_and_click_cannot_move_to_another_search_or_source() {
        use iced::mouse::ScrollDelta;
        let mut source = simple_results_source();
        let mut picker = Form::new(FormKind::QuickOpen, String::new());
        picker.set_input("%config".into(), &source);
        let painted = picker.simple_rows.last().unwrap().clone();
        let first = picker.simple_rows[0].clone();
        let step = ScrollDelta::Lines { x: 0.0, y: -1.0 };
        picker.pressed_query = Some(first.clone());
        picker.set_input("%config1".into(), &source);
        assert!(picker.simple_rows.len() > 1);
        picker.scroll_simple(&painted, step);
        assert_eq!(picker.selected, 0);
        assert!(PaletteClick::Simple(first)
            .resolve(&mut picker, &source)
            .is_none());

        source.column += 1;
        picker.set_input("%config".into(), &source);
        picker.scroll_simple(&painted, step);
        assert_eq!(picker.selected, 0);
        let refreshed = picker.simple_rows.last().unwrap().clone();
        picker.scroll_simple(&refreshed, step);
        assert_eq!(picker.selected, 1);
        source.capabilities.retain(|id| id != "simple_buffers");
        assert!(picker.quick_action_command(&source).is_err());
        picker.set_input("%config1".into(), &source);
        assert_eq!(picker.simple_rows.len(), 1);
        assert!(!picker.simple_rows[0].is_direct());
    }

    #[test]
    fn workbench_shortcuts_require_the_painted_source_and_an_empty_picker() {
        let mut picker = Form::new(FormKind::QuickOpen, String::new());
        let mut source = Vim9Snapshot {
            connected: true,
            mode: "n".into(),
            buffer: 3,
            window: 1001,
            changedtick: 7,
            line: 4,
            column: 8,
            ..Default::default()
        };
        assert_eq!(WorkbenchShortcut::available(&picker, &source).count(), 0);
        source.capabilities = vec!["simple_changes".into(), "simple_actions".into()];
        let buttons = WorkbenchShortcut::available(&picker, &source).collect::<Vec<_>>();
        assert_eq!(
            buttons.iter().map(|(_, label)| *label).collect::<Vec<_>>(),
            ["Actions", "Changes"]
        );
        let item = buttons[0].0;
        picker.pressed_shortcut = Some(buttons[1].0);
        assert!(PaletteClick::Shortcut(item)
            .resolve(&mut picker, &source)
            .is_none());
        assert!(picker.pressed_shortcut.is_none());
        picker.pressed_shortcut = Some(item);
        assert_eq!(
            serde_json::to_value(
                PaletteClick::Shortcut(item)
                    .resolve(&mut picker, &source)
                    .unwrap()
                    .unwrap()
            )
            .unwrap(),
            serde_json::json!({"action":"workbench", "command":"simple_actions", "buffer":3, "window":1001, "changedtick":7, "line":4, "column":8})
        );
        for change in [
            |s: &mut Vim9Snapshot| s.buffer += 1,
            |s: &mut Vim9Snapshot| s.window += 1,
            |s: &mut Vim9Snapshot| s.changedtick += 1,
            |s: &mut Vim9Snapshot| s.line += 1,
            |s: &mut Vim9Snapshot| s.column += 1,
            |s: &mut Vim9Snapshot| s.connected = false,
            |s: &mut Vim9Snapshot| s.waiting_for_input = true,
            |s: &mut Vim9Snapshot| s.capabilities.clear(),
        ] {
            let mut source = source.clone();
            change(&mut source);
            picker.pressed_shortcut = Some(item);
            assert!(PaletteClick::Shortcut(item)
                .resolve(&mut picker, &source)
                .unwrap()
                .is_err());
        }
        picker.kind = FormKind::Goto;
        assert_eq!(WorkbenchShortcut::available(&picker, &source).count(), 0);
        picker.pressed_shortcut = Some(item);
        assert!(PaletteClick::Shortcut(item)
            .resolve(&mut picker, &source)
            .is_none());
        picker.kind = FormKind::QuickOpen;
        picker.value = ">".into();
        assert_eq!(WorkbenchShortcut::available(&picker, &source).count(), 0);
        picker.pressed_shortcut = Some(item);
        assert!(PaletteClick::Shortcut(item)
            .resolve(&mut picker, &source)
            .is_none());
        // The complete command list can be longer than the file result limit.
        let commands = vim9::vim9_palette_matches("", usize::MAX);
        let last = commands.len() - 1;
        assert!(last >= QUICK_MATCH_LIMIT);
        source.capabilities = Vim9WorkbenchAction::ALL
            .iter()
            .map(|action| action.capability().into())
            .collect();
        // Enabling the entire catalog also requires a live debugger stop.
        source.workbench.debug_epoch = 1;
        source.workbench.debug_phase = "paused".into();
        let mut palette = Form::new(FormKind::QuickOpen, String::new());
        palette.set_input(">".into(), &source);
        palette.selected = last;
        assert!(palette.quick_action_command(&source).is_ok());
    }

    #[test]
    fn workbench_sections_only_filter_live_pickers_and_keep_source_bound_actions() {
        let mut snapshot = Vim9Snapshot {
            connected: true,
            mode: "n".into(),
            buffer: 3,
            window: 1001,
            changedtick: 7,
            line: 4,
            column: 8,
            capabilities: vec!["simple_git_status".into()],
            ..Default::default()
        };
        snapshot.workbench.provider = "simple".into();
        let mut form = Form::new(FormKind::QuickOpen, ">save".into());
        form.selected = 9;
        form.error = Some("old feedback".into());
        assert!(!select_workbench_section(
            &mut form,
            ">old",
            ">simplegit",
            &snapshot
        ));
        assert_eq!(form.value, ">save");
        assert!(!select_workbench_section(
            &mut form,
            ">save",
            ">:!arbitrary",
            &snapshot
        ));
        assert!(select_workbench_section(
            &mut form,
            ">save",
            ">simplegit",
            &snapshot
        ));
        assert_eq!(form.selected, 0);
        assert!(form.error.is_none());
        let command = Vim9PaletteCommand::Workbench(vim9::Vim9WorkbenchAction::SimpleGitStatus);
        assert!(quick_palette_click(&form, ">save", command, &snapshot).is_none());
        assert_eq!(
            serde_json::to_value(
                quick_palette_click(&form, ">simplegit", command, &snapshot)
                    .unwrap()
                    .unwrap()
            )
            .unwrap(),
            serde_json::json!({"action":"workbench", "command":"simple_git_status", "buffer":3, "window":1001, "changedtick":7, "line":4, "column":8})
        );
        snapshot.capabilities.clear();
        assert!(quick_palette_click(&form, ">simplegit", command, &snapshot)
            .unwrap()
            .is_err());
        snapshot.workbench.provider.clear();
        assert!(!select_workbench_section(
            &mut form,
            ">simplegit",
            ">simplecc",
            &snapshot
        ));
        snapshot.workbench.provider = "simple".into();
        form.kind = FormKind::Goto;
        assert!(!select_workbench_section(
            &mut form,
            ">simplegit",
            ">simplecc",
            &snapshot
        ));
    }
    #[test]
    fn terminal_modes_keep_diagnostic_function_keys_with_vim() {
        for visible in [false, true] {
            for mode in ["t", "nt", "ntT"] {
                for modifiers in [keyboard::Modifiers::empty(), keyboard::Modifiers::SHIFT] {
                    assert_eq!(
                        native_shortcut(
                            &keyboard::Key::Named(keyboard::key::Named::F8),
                            modifiers,
                            diagnostic_shortcuts_enabled(visible, mode)
                        ),
                        None
                    );
                }
            }
        }
        for mode in ["n", "i", "v", "no"] {
            assert!(diagnostic_shortcuts_enabled(true, mode));
            assert!(!diagnostic_shortcuts_enabled(false, mode));
        }
    }
    #[test]
    fn startup_and_closing_do_not_own_shell_persistence_or_force_editor_exit() {
        let source = include_str!("vim9_ide.rs")
            // Small test-only helpers can precede production methods. Stop
            // at this test module, rather than truncating at those helpers.
            .split("\n#[cfg(test)]\nmod tests {")
            .next()
            .unwrap();
        assert!(!source.contains("save_session_snapshot("));
        assert!(!source.contains("try_acquire_instance_lock("));
        assert!(!source.contains("Frost::new("));
        assert!(source.contains("self.session.is_none() || self.child_exited"));
        assert!(source.contains("self.send(Vim9Command::Quit)"));
        assert!(!source.contains("qa!"));
    }
}

#[cfg(test)]
#[path = "vim9_ide_native_tests.rs"]
mod native_tests;

#[cfg(test)]
mod explicit_entry_tests {
    #[test]
    fn queued_paint_cannot_revive_or_cross_an_entry() {
        let old = uuid::Uuid::new_v4();
        let next = uuid::Uuid::new_v4();
        assert!(super::accepts_render_entry(Some(old), old, false));
        assert!(!super::accepts_render_entry(None, old, false));
        assert!(!super::accepts_render_entry(Some(old), old, true));
        assert!(!super::accepts_render_entry(Some(next), old, false));
        assert!(super::accepts_render_entry(Some(next), next, false));
    }
}
