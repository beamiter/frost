//! Read-only, bounded previews bound to their original local or remote source.
use crate::preview_navigation::{match_background, ImageZoom, SourceMatches};
use crate::preview_syntax::{
    format_byte_size, parse_markdown_blocks, tokenize_single_line, Language, MdBlock,
};
use crate::{native_shell::InspectorTab, remote_fs, sidebar, Frost, Message, ToastKind};
use iced::widget::{
    button, canvas, checkbox, column, container, mouse_area, pick_list, rich_text, row, scrollable,
    span, stack, text, text_input, Space,
};
use iced::{keyboard, Color, Element, Length, Task};
use jterm_core::link::SourceLocation;
use jterm_protocol::terminal::Attachment;
use std::io::Read;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

const BYTE_LIMIT: u64 = 2 * 1024 * 1024;
const PIXEL_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub(crate) enum Content {
    Text(String),
    Image {
        handle: iced::widget::image::Handle,
        width: u32,
        height: u32,
    },
}
#[derive(Debug, Clone)]
pub(crate) struct Preview {
    pub path: PathBuf,
    pub content: Content,
    pub location: Option<(usize, Option<usize>)>,
    lines: Vec<usize>,
}

/// Source coordinates are one-based. Invalid/overflowing coordinates never
/// influence path resolution or allocate a padding buffer.
fn source_location(path: &str) -> Option<(&str, usize, Option<usize>)> {
    let (prefix, last) = path.rsplit_once(':')?;
    let positive = |value: &str| {
        if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        value.parse::<usize>().ok().filter(|value| *value > 0)
    };
    let last = positive(last)?;
    match prefix.rsplit_once(':') {
        Some((path, line)) if line.bytes().all(|b| b.is_ascii_digit()) => {
            Some((path, positive(line)?, Some(last)))
        }
        _ => Some((prefix, last, None)),
    }
}

fn source_line<'a>(source: &'a str, offsets: &[usize], index: usize) -> &'a str {
    let start = offsets[index];
    let end = offsets.get(index + 1).copied().unwrap_or(source.len());
    let line = &source[start..end];
    match line.strip_suffix('\n') {
        Some(line) => line.strip_suffix('\r').unwrap_or(line),
        None => line,
    }
}

fn source_column(line: &str, column: usize) -> Option<Range<usize>> {
    let (start, character) = line.char_indices().nth(column.checked_sub(1)?)?;
    Some(start..start + character.len_utf8())
}

/// Match only the frozen, still-live request, never just the current filename.
pub(crate) fn accepts_request(
    expected: Option<(usize, u64)>,
    actual: (usize, u64),
    active: Option<usize>,
) -> bool {
    expected == Some(actual) && active == Some(actual.0)
}

fn relative_path(path: &str, cwd: &Path) -> Result<PathBuf, String> {
    if path.len() > 4096 || cwd.as_os_str().len() > 4096 {
        return Err("Preview path is too long".into());
    }
    if !cwd.is_absolute()
        || cwd.to_str().is_none_or(|value| {
            value.chars().any(|c| {
                c.is_control() || jterm_core::review_input::is_visual_spoofing_character(c)
            })
        })
        || path
            .chars()
            .any(|c| c.is_control() || jterm_core::review_input::is_visual_spoofing_character(c))
    {
        return Err("A safe absolute terminal working directory is required".into());
    }
    let path = Path::new(path);
    let path = if path.is_absolute() {
        path.strip_prefix(cwd)
            .map_err(|_| "Preview is limited to the terminal working directory")?
    } else {
        path
    };
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(s) => result.push(s),
            Component::CurDir => {}
            Component::ParentDir if result.pop() => {}
            _ => return Err("Preview path leaves the terminal working directory".into()),
        }
    }
    if result.as_os_str().is_empty() {
        return Err("Choose a regular file".into());
    }
    Ok(result)
}

#[derive(Debug)]
struct OpenError {
    message: String,
    missing_final_component: bool,
}
impl OpenError {
    fn rejected(error: impl std::fmt::Display) -> Self {
        Self {
            message: error.to_string(),
            missing_final_component: false,
        }
    }
    #[cfg(target_os = "linux")]
    fn component(error: std::io::Error, last: bool) -> Self {
        Self {
            missing_final_component: last && error.kind() == std::io::ErrorKind::NotFound,
            message: error.to_string(),
        }
    }
}

// Walk from a pinned directory descriptor. Refuse symlinks at every component,
// including races after validation; O_NONBLOCK prevents FIFO/device open hangs.
#[cfg(target_os = "linux")]
fn open_regular(cwd: &Path, relative: &Path) -> Result<std::fs::File, OpenError> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    let mut dir = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(cwd)
        .map_err(OpenError::rejected)?;
    let components: Vec<_> = relative.components().collect();
    for (index, component) in components.iter().enumerate() {
        let name = CString::new(component.as_os_str().as_bytes()).map_err(OpenError::rejected)?;
        let last = index + 1 == components.len();
        let flags = (if last { libc::O_PATH } else { libc::O_RDONLY })
            | libc::O_CLOEXEC
            | libc::O_NOFOLLOW
            | libc::O_NONBLOCK
            | if last { 0 } else { libc::O_DIRECTORY };
        // SAFETY: name is NUL-terminated; dir owns a valid descriptor. Successful
        // openat returns a new descriptor whose sole owner is the File below.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(OpenError::component(std::io::Error::last_os_error(), last));
        }
        let file = unsafe { std::fs::File::from_raw_fd(fd) };
        if last {
            if !file.metadata().map_err(OpenError::rejected)?.is_file() {
                return Err(OpenError::rejected("Only regular files can be previewed"));
            }
            // Reopen the checked, pinned inode, not the attacker-controlled path.
            // O_PATH above never opens a device/FIFO for I/O.
            return std::fs::File::open(format!("/proc/self/fd/{}", file.as_raw_fd()))
                .map_err(OpenError::rejected);
        }
        dir = file;
    }
    Err(OpenError::rejected("Choose a regular file"))
}
#[cfg(not(target_os = "linux"))]
fn open_regular(_: &Path, _: &Path) -> Result<std::fs::File, OpenError> {
    Err(OpenError::rejected(
        "Safe local preview is not supported on this platform",
    ))
}

#[derive(Clone)]
struct ReadTarget {
    base: PathBuf,
    relative: PathBuf,
    fallback: Option<(PathBuf, usize, Option<usize>)>,
    location: Option<SourceLocation>,
    remote: Option<RemoteRead>,
}

#[derive(Clone)]
struct RemoteRead {
    host: jterm_core::jsh_remote::RemoteHostConfig,
    label: String,
    generation: u64,
}

impl ReadTarget {
    fn reference(path: &str, cwd: &Path, location: Option<SourceLocation>) -> Result<Self, String> {
        let relative = relative_path(path, cwd)?;
        let fallback = if location.is_none() {
            source_location(path).and_then(|(path, line, column)| {
                relative_path(path, cwd)
                    .ok()
                    .map(|path| (path, line, column))
            })
        } else {
            None
        };
        Ok(Self {
            base: cwd.into(),
            relative,
            fallback,
            location,
            remote: None,
        })
    }

    fn tree_file(path: &Path) -> Result<Self, String> {
        let relative = path
            .strip_prefix("/")
            .map_err(|_| "Choose an absolute local file")?;
        if relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err("Choose an absolute local file without parent components".into());
        }
        Ok(Self {
            base: PathBuf::from("/"),
            relative: relative.to_path_buf(),
            fallback: None,
            location: None,
            remote: None,
        })
    }

    fn is_current(&self, sidebar: &sidebar::Sidebar) -> bool {
        self.remote.as_ref().is_none_or(|remote| {
            sidebar.accepts_generation(remote.generation) && !sidebar.location_change_pending()
        })
    }

    fn load(self) -> Result<Preview, String> {
        let Self {
            base,
            mut relative,
            fallback,
            location,
            remote,
        } = self;
        if let Some(remote) = remote {
            let path = base.join(relative);
            let (image, limit, _) = preview_format(&path);
            let bytes = remote_fs::read_preview(&remote.host, &path, limit as usize)
                .map_err(|error| error.to_string())?;
            return decode_preview(bytes, path, None, image);
        }
        let mut location = location.map(|location| (location.line, location.column));
        let file = match open_regular(&base, &relative) {
            Ok(file) => file,
            Err(original) => {
                // Only a missing final component permits the disclosed fallback.
                let Some((path, line, column)) =
                    fallback.filter(|_| original.missing_final_component)
                else {
                    return Err(original.message);
                };
                relative = path;
                location = Some((line, column));
                open_regular(&base, &relative).map_err(|error| error.message)?
            }
        };
        read_preview(file, base.join(relative), location)
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn read_tree_notebook(path: &Path) -> Result<String, String> {
    use jterm_core::notebook::MAX_LOCAL_NOTEBOOK_BYTES;
    let target = ReadTarget::tree_file(path)?;
    let file = open_regular(&target.base, &target.relative).map_err(|error| error.message)?;
    let limit = MAX_LOCAL_NOTEBOOK_BYTES as u64;
    if file.metadata().map_err(|error| error.to_string())?.len() > limit {
        return Err("Notebook exceeds 1 MiB".into());
    }
    let mut source = String::new();
    file.take(limit + 1)
        .read_to_string(&mut source)
        .map_err(|error| error.to_string())?;
    if source.len() > MAX_LOCAL_NOTEBOOK_BYTES {
        return Err("Notebook exceeds 1 MiB".into());
    }
    Ok(source)
}

#[cfg(test)]
pub(crate) fn load(path: &str, cwd: &Path) -> Result<Preview, String> {
    ReadTarget::reference(path, cwd, None)?.load()
}

fn preview_format(path: &Path) -> (bool, u64, &'static str) {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("");
    let image = ["png", "jpg", "jpeg"]
        .iter()
        .any(|expected| extension.eq_ignore_ascii_case(expected));
    let (limit, size_error) = if image {
        (BYTE_LIMIT, "PNG/JPEG preview exceeds the 2 MiB limit")
    } else {
        (64 * 1024, "Text preview exceeds the 64 KiB limit")
    };
    (image, limit, size_error)
}

fn read_preview(
    mut file: std::fs::File,
    path: PathBuf,
    location: Option<(usize, Option<usize>)>,
) -> Result<Preview, String> {
    let (image, limit, size_error) = preview_format(&path);
    let length = file.metadata().map_err(|error| error.to_string())?.len();
    if length > limit {
        return Err(size_error.into());
    }
    let mut bytes = Vec::with_capacity(length as usize);
    file.by_ref()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > limit {
        return Err(size_error.into());
    }
    decode_preview(bytes, path, location, image)
}

fn decode_preview(
    bytes: Vec<u8>,
    path: PathBuf,
    location: Option<(usize, Option<usize>)>,
    image: bool,
) -> Result<Preview, String> {
    let content = if image {
        let mut reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format()
            .map_err(|e| e.to_string())?;
        if !matches!(
            reader.format(),
            Some(image::ImageFormat::Png | image::ImageFormat::Jpeg)
        ) {
            return Err("Only PNG and JPEG image previews are supported".into());
        }
        let (width, height) = reader.into_dimensions().map_err(|e| e.to_string())?;
        if width == 0 || height == 0 || width > 4096 || height > 4096 {
            return Err("Image preview requires nonzero edges up to 4096 pixels".into());
        }
        if u64::from(width) * u64::from(height) > PIXEL_LIMIT {
            return Err("Image exceeds the 4 megapixel limit".into());
        }
        reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format()
            .map_err(|e| e.to_string())?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        limits.max_alloc = Some(32 * 1024 * 1024);
        reader.limits(limits);
        let rgba = reader.decode().map_err(|e| e.to_string())?.into_rgba8();
        if rgba.dimensions() != (width, height) {
            return Err("Image decoder reported inconsistent dimensions".into());
        }
        Content::Image {
            handle: iced::widget::image::Handle::from_rgba(width, height, rgba.into_raw()),
            width,
            height,
        }
    } else {
        let text =
            String::from_utf8(bytes).map_err(|_| "File is not UTF-8 text or a supported image")?;
        // A single initial UTF-8 signature identifies the text encoding, not
        // visible content. Do not strip embedded/repeated BOMs or normalize paths.
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        if text.chars().any(|c| {
            !matches!(c, '\n' | '\r' | '\t')
                && (c.is_control() || jterm_core::review_input::is_visual_spoofing_character(c))
        }) {
            return Err("Text contains unsafe control or formatting characters".into());
        }
        Content::Text(text.to_owned())
    };
    let mut lines = Vec::new();
    if let Content::Text(value) = &content {
        lines.push(0);
        lines.extend(value.match_indices('\n').map(|(offset, _)| offset + 1));
    }
    Ok(Preview {
        path,
        content,
        location,
        lines,
    })
}

#[derive(Debug, Clone)]
pub(crate) enum Action {
    Confirm,
    Close,
    Reload,
    CopyPath,
    CopyText,
    CopyLine,
    EditLine(String),
    Jump,
    SelectLine(usize),
    ToggleWrap,
    ToggleMarkdown,
    ToggleFind,
    EditFind(String),
    SetMatchCase(bool),
    FindStep {
        previous: bool,
    },
    Scrolled {
        x: f32,
        y: f32,
        viewport_height: f32,
    },
    SetZoom(ImageZoom),
    ZoomIn,
    ZoomOut,
    ToggleCheckerboard,
}

enum Phase {
    Confirm,
    Reading,
    Failed(Option<String>),
    Ready(Preview),
}

struct Page {
    session: usize,
    token: u64,
    view_token: u64,
    target: ReadTarget,
    phase: Phase,
    notice: Option<String>,
    line_input: String,
    selected_line: Option<usize>,
    reported_column: Option<usize>,
    find_open: bool,
    find_query: String,
    match_case: bool,
    matches: SourceMatches,
    scroll_x: f32,
    scroll_y: f32,
    viewport_height: f32,
    zoom: ImageZoom,
    wrap_enabled: bool,
    markdown_rendered: bool,
    checkerboard: bool,
}

impl Page {
    fn selected_line_text(&self) -> Option<&str> {
        let Phase::Ready(Preview {
            content: Content::Text(text),
            lines,
            ..
        }) = &self.phase
        else {
            return None;
        };
        if text.is_empty() {
            return None;
        }
        let index = self.selected_line?.checked_sub(1)?;
        lines.get(index)?;
        Some(source_line(text, lines, index))
    }

    fn update_matches(&mut self) {
        self.matches.clear_active();
        if let Phase::Ready(Preview {
            content: Content::Text(text),
            ..
        }) = &self.phase
        {
            self.matches.update(text, &self.find_query, self.match_case);
        }
    }

    fn reported_column_range(&self, row: usize, line: &str) -> Option<Range<usize>> {
        self.selected_line.filter(|&selected| selected == row)?;
        source_column(line, self.reported_column?)
    }

    fn reveal_prefix(&self) -> Option<String> {
        let row = self.selected_line?;
        let line = self.selected_line_text()?;
        let Phase::Ready(preview) = &self.phase else {
            return None;
        };
        let start = self
            .matches
            .active()
            .filter(|hit| self.find_open && hit.line == row)
            .map(|hit| hit.start)
            .or_else(|| {
                self.reported_column_range(row, line)
                    .map(|column| column.start)
            })?;
        let digits = preview.lines.len().to_string().len();
        let prefix = line.get(..start)?;
        Some(format!("{row:>digits$}  {prefix}"))
    }

    fn select_line(&mut self, line: usize) {
        self.selected_line = Some(line);
        self.reported_column = None;
        self.line_input = line.to_string();
        self.notice = None;
    }

    /// Publish a new snapshot after the worker finishes. A failed reload leaves
    /// the existing content, scroll position and search results usable.
    fn finish_read(&mut self, result: Result<Preview, String>) -> bool {
        let preview = match result {
            Ok(preview) => preview,
            Err(error) => {
                if matches!(self.phase, Phase::Ready(_)) {
                    self.notice =
                        Some(format!("Reload failed. Showing the last preview.\n{error}"));
                } else {
                    self.phase = Phase::Failed(Some(error));
                }
                return false;
            }
        };
        if let Ok(relative) = preview.path.strip_prefix(&self.target.base) {
            self.target.relative = relative.to_path_buf();
            self.target.fallback = None;
        }
        if let Some((line, column)) = preview.location {
            self.select_line(line);
            self.reported_column = column;
        }
        match &preview.content {
            Content::Text(text) => self.matches.update(text, &self.find_query, self.match_case),
            Content::Image { .. } => self.matches = SourceMatches::default(),
        }
        let reveal = preview.location.is_some();
        self.phase = Phase::Ready(preview);
        reveal
    }
}

struct KeyboardOwner {
    window: iced::window::Id,
    attachment: Attachment,
    view_token: u64,
}

struct HeldEscape {
    physical_key: keyboard::key::Physical,
    dismiss_on_release: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum EscapeAction {
    Pass,
    Consume,
    Close,
}

#[derive(Default)]
pub(crate) struct Panel {
    page: Option<Page>,
    reader: Option<(usize, u64)>,
    next_token: u64,
    keyboard_owner: Option<KeyboardOwner>,
    held_escape: Option<HeldEscape>,
    #[cfg(target_os = "linux")]
    pub(crate) notebook: crate::notebook::Panel,
}

impl Panel {
    pub(crate) fn owns_keyboard(&self) -> bool {
        self.keyboard_owner.is_some()
    }

    pub(crate) fn release_keyboard(&mut self) -> bool {
        // Keep consuming a captured key until release, even if focus moves.
        if let Some(held) = &mut self.held_escape {
            held.dismiss_on_release = false;
        }
        self.keyboard_owner.take().is_some()
    }

    fn route_escape(&mut self, event: &keyboard::Event, composing: bool) -> EscapeAction {
        use keyboard::{key::Named, Event, Key};
        match event {
            Event::KeyPressed {
                key: Key::Named(Named::Escape),
                physical_key,
                repeat,
                modifiers,
                ..
            } => {
                if self
                    .held_escape
                    .as_ref()
                    .is_some_and(|held| held.physical_key == *physical_key)
                {
                    // X11 can label the first repeat after native refocus as
                    // a fresh press. Only an observed release retires it.
                    return EscapeAction::Consume;
                }
                if *repeat {
                    return if self.owns_keyboard() {
                        EscapeAction::Consume
                    } else {
                        EscapeAction::Pass
                    };
                }
                if self.owns_keyboard() && modifiers.is_empty() && !composing {
                    self.held_escape = Some(HeldEscape {
                        physical_key: *physical_key,
                        dismiss_on_release: true,
                    });
                    EscapeAction::Consume
                } else {
                    EscapeAction::Pass
                }
            }
            Event::KeyReleased { physical_key, .. }
                if self
                    .held_escape
                    .as_ref()
                    .is_some_and(|held| held.physical_key == *physical_key) =>
            {
                let dismiss = self
                    .held_escape
                    .take()
                    .is_some_and(|held| held.dismiss_on_release);
                if dismiss && self.owns_keyboard() {
                    EscapeAction::Close
                } else {
                    EscapeAction::Consume
                }
            }
            _ => EscapeAction::Pass,
        }
    }

    pub(crate) fn is_visible_for(&self, active: Option<usize>) -> bool {
        #[cfg(target_os = "linux")]
        if self.notebook.visible_for(active) {
            return true;
        }
        self.page
            .as_ref()
            .is_some_and(|page| Some(page.session) == active)
    }

    fn accept_completion(
        &mut self,
        session: usize,
        token: u64,
        active: Option<usize>,
    ) -> Option<&mut Page> {
        if self.reader != Some((session, token)) {
            return None;
        }
        self.reader = None;
        self.page.as_mut().filter(|page| {
            accepts_request(Some((page.session, page.token)), (session, token), active)
        })
    }

    pub(crate) fn close(&mut self) {
        // The reading slot remains occupied until its blocking task returns.
        self.release_keyboard();
        self.page = None;
        #[cfg(target_os = "linux")]
        self.notebook.close();
    }
}

fn display_path(path: &Path) -> String {
    let value = path
        .to_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{:?}", path.as_os_str()));
    jterm_core::review_input::safe_inline_display(&value, 32 * 1024)
}

fn location_label(line: usize, column: Option<usize>) -> String {
    match column {
        Some(column) => format!("Line {line}, column {column} (reported)"),
        None => format!("Line {line}"),
    }
}

fn source_scroll_id(token: u64) -> iced::widget::Id {
    iced::widget::Id::from(format!("local-file-preview-source-{token}"))
}

fn image_scroll_id(token: u64, zoom: ImageZoom) -> iced::widget::Id {
    iced::widget::Id::from(format!("local-file-preview-image-{token}-{zoom}"))
}

fn find_input_id(token: u64) -> iced::widget::Id {
    iced::widget::Id::from(format!("local-file-preview-find-{token}"))
}

fn both_axes() -> scrollable::Direction {
    scrollable::Direction::Both {
        vertical: scrollable::Scrollbar::default(),
        horizontal: scrollable::Scrollbar::default(),
    }
}

impl Frost {
    pub(crate) fn sync_file_preview_keyboard_owner(&mut self) {
        let Some(owner) = &self.file_preview.keyboard_owner else {
            return;
        };
        let current = self.focused
            && self.owner_window == Some(owner.window)
            && self.terminal_input_unblocked()
            && !self.overlay_owns_escape()
            && self.reference_inspector_visible()
            && self.reference_inspector_tab == InspectorTab::Files
            && self.file_preview.page.as_ref().is_some_and(|page| {
                page.view_token == owner.view_token
                    && page.target.is_current(&self.sidebar)
                    && self.sessions.get(self.active).is_some_and(|session| {
                        session.id == page.session
                            && !session.transcript_read_only()
                            && session.view_attachment.matches(&owner.attachment)
                    })
            });
        if !current {
            self.file_preview.release_keyboard();
        }
    }

    pub(crate) fn route_file_preview_escape(
        &mut self,
        event: &keyboard::Event,
    ) -> Option<Task<Message>> {
        let composing =
            self.file_preview.owns_keyboard() && self.native_enter_ownership.lock().ime_composing();
        match self.file_preview.route_escape(event, composing) {
            EscapeAction::Pass => None,
            EscapeAction::Consume => Some(Task::none()),
            EscapeAction::Close => {
                if let Some(page) = self
                    .file_preview
                    .page
                    .as_mut()
                    .filter(|page| page.find_open)
                {
                    page.find_open = false;
                    return Some(Task::none());
                }
                Some(self.close_file_preview_from_input())
            }
        }
    }

    fn close_file_preview_from_input(&mut self) -> Task<Message> {
        let return_focus = self.file_preview.owns_keyboard();
        self.file_preview.close();
        if return_focus {
            Self::focus_terminal_input_widget()
        } else {
            Task::none()
        }
    }

    pub(crate) fn begin_file_preview(
        &mut self,
        session_id: usize,
        path: &str,
        location: Option<SourceLocation>,
    ) -> Task<Message> {
        let Some(session) = self
            .sessions
            .get(self.active)
            .filter(|s| s.id == session_id)
        else {
            return Task::none();
        };
        if session.managed_remote
            || session.observed_ssh_command().is_some()
            || session.transcript_read_only()
        {
            self.push_toast(
                "Local preview is unavailable for remote or restored output",
                ToastKind::Warning,
            );
            return Task::none();
        }
        let Some(cwd) = session.cwd_cache.clone().or_else(|| session.cwd()) else {
            self.push_toast(
                "Terminal working directory is required for local preview",
                ToastKind::Warning,
            );
            return Task::none();
        };
        self.present_file_preview(
            session_id,
            ReadTarget::reference(path, Path::new(&cwd), location),
            true,
        )
    }

    pub(crate) fn preview_file_tree_path(&mut self, path: &Path) -> Task<Message> {
        let Some(session) = self.sessions.get(self.active) else {
            return Task::none();
        };
        let target = ReadTarget::tree_file(path).and_then(|mut target| {
            if self.sidebar.location.is_remote() {
                if self.sidebar.location_change_pending() {
                    return Err("Wait for the Files source to finish opening".into());
                }
                let location = &self.sidebar.location;
                let hosts = self.sidebar.hosts_snapshot();
                target.remote = Some(RemoteRead {
                    host: remote_fs::remote_host(location, hosts)
                        .map_err(|error| error.to_string())?
                        .clone(),
                    label: location.label(hosts),
                    generation: self.sidebar.generation(),
                });
            }
            Ok(target)
        });
        self.present_file_preview(session.id, target, false)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn open_files_notebook(&mut self, path: &Path) -> Task<Message> {
        let Some(session) = self.sessions.get(self.active) else {
            return Task::none();
        };
        let id = match self.file_preview.notebook.open(session.id) {
            Ok(id) => id,
            Err(error) => {
                self.push_toast(error, ToastKind::Warning);
                return Task::none();
            }
        };
        self.file_preview.release_keyboard();
        self.file_preview.page = None;
        self.show_file_inspector();
        let path = path.to_owned();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || crate::notebook::Snapshot::load(&path))
                    .await
                    .unwrap_or_else(|_| Err("Notebook reader stopped".into()))
            },
            move |result| Message::NotebookLoaded(id, result),
        )
    }

    fn present_file_preview(
        &mut self,
        session_id: usize,
        target: Result<ReadTarget, String>,
        confirm: bool,
    ) -> Task<Message> {
        let target = match target {
            Ok(target) => target,
            Err(error) => {
                self.push_toast(error, ToastKind::Warning);
                return Task::none();
            }
        };
        let Some(token) = self.file_preview.next_token.checked_add(1) else {
            return Task::none();
        };
        #[cfg(target_os = "linux")]
        self.file_preview.notebook.close();
        self.file_preview.release_keyboard();
        self.file_preview.next_token = token;
        self.file_preview.page = Some(Page {
            session: session_id,
            token,
            view_token: token,
            target,
            phase: if confirm {
                Phase::Confirm
            } else {
                Phase::Failed(None)
            },
            notice: None,
            line_input: String::new(),
            selected_line: None,
            reported_column: None,
            find_open: false,
            find_query: String::new(),
            match_case: true,
            matches: SourceMatches::default(),
            scroll_x: 0.0,
            scroll_y: 0.0,
            viewport_height: (self.win_size.height - 240.0).max(80.0),
            zoom: ImageZoom::Fit,
            wrap_enabled: false,
            markdown_rendered: false,
            checkerboard: true,
        });
        self.show_file_inspector();
        if confirm {
            self.file_preview.keyboard_owner = self
                .owner_window
                .zip(
                    self.sessions
                        .get(self.active)
                        .and_then(|session| session.view_attachment.input_ticket()),
                )
                .map(|(window, attachment)| KeyboardOwner {
                    window,
                    attachment,
                    view_token: token,
                });
            self.sync_file_preview_keyboard_owner();
            if self.file_preview.owns_keyboard() {
                // The approval has no text field. Clear any earlier chrome focus.
                Self::focus_terminal_input_widget()
            } else {
                Task::none()
            }
        } else {
            self.start_file_preview_read()
        }
    }

    fn show_file_inspector(&mut self) {
        self.reference_inspector_tab = InspectorTab::Files;
        self.reference_navigation_drawer = false;
        self.reference_inspector_open = true;
        self.reference_inspector_drawer = true;
        self.sidebar_files_focused = false;
        self.sync_reference_inspector_geometry();
    }

    fn start_file_preview_read(&mut self) -> Task<Message> {
        let Some(page) = &mut self.file_preview.page else {
            return Task::none();
        };
        if !page.target.is_current(&self.sidebar) {
            self.file_preview.close();
            return Task::none();
        }
        if self.file_preview.reader.is_some() {
            page.notice = Some("Another preview is still reading. Try again shortly.".into());
            return Task::none();
        }
        let Some(token) = self.file_preview.next_token.checked_add(1) else {
            return Task::none();
        };
        self.file_preview.next_token = token;
        let session = page.session;
        let target = page.target.clone();
        page.token = token;
        if !matches!(page.phase, Phase::Ready(_)) {
            page.phase = Phase::Reading;
        }
        page.notice = None;
        self.file_preview.reader = Some((session, token));
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || target.load())
                    .await
                    .unwrap_or_else(|_| Err("File preview worker failed".into()))
            },
            move |result| Message::FilePreviewLoaded(session, token, result),
        )
    }

    pub(crate) fn file_preview_loaded(
        &mut self,
        session: usize,
        token: u64,
        result: Result<Preview, String>,
    ) -> Task<Message> {
        let active = self.sessions.get(self.active).map(|session| session.id);
        if self
            .file_preview
            .page
            .as_ref()
            .is_some_and(|page| !page.target.is_current(&self.sidebar))
        {
            self.file_preview.close();
        }
        let Some(page) = self.file_preview.accept_completion(session, token, active) else {
            return Task::none();
        };
        if page.finish_read(result) {
            self.reveal_file_preview_line()
        } else {
            Task::none()
        }
    }

    pub(crate) fn update_file_preview(&mut self, token: u64, action: Action) -> Task<Message> {
        let active = self.sessions.get(self.active);
        let Some(page) = self.file_preview.page.as_mut().filter(|page| {
            page.token == token
                && Some(page.session) == active.map(|session| session.id)
                && page.target.is_current(&self.sidebar)
        }) else {
            return Task::none();
        };
        match action {
            Action::Confirm if matches!(page.phase, Phase::Confirm) => {
                let still_local = active.is_some_and(|session| {
                    !session.managed_remote
                        && !session.transcript_read_only()
                        && session.observed_ssh_command().is_none()
                        && session
                            .cwd_cache
                            .clone()
                            .or_else(|| session.cwd())
                            .as_deref()
                            == page.target.base.to_str()
                });
                if !still_local {
                    page.notice =
                        Some("Terminal context changed. Click the file reference again.".into());
                    return Task::none();
                }
                return self.start_file_preview_read();
            }
            Action::Reload if matches!(page.phase, Phase::Ready(_) | Phase::Failed(_)) => {
                return self.start_file_preview_read();
            }
            Action::Close => return self.close_file_preview_from_input(),
            Action::CopyPath => {
                if let Phase::Ready(preview) = &page.phase {
                    let copied = display_path(&preview.path);
                    self.push_toast("Copied file path", ToastKind::Info);
                    return iced::clipboard::write(copied);
                }
            }
            Action::CopyText => {
                if let Phase::Ready(Preview {
                    content: Content::Text(value),
                    ..
                }) = &page.phase
                {
                    let copied = value.clone();
                    self.push_toast("Copied preview text", ToastKind::Info);
                    return iced::clipboard::write(copied);
                }
            }
            Action::CopyLine => {
                if let Some(line) = page.selected_line_text() {
                    let copied = line.to_owned();
                    self.push_toast("Copied selected line", ToastKind::Info);
                    return iced::clipboard::write(copied);
                }
            }
            Action::EditLine(value) => {
                page.line_input = value.chars().take(20).collect();
            }
            Action::Jump => {
                if let Phase::Ready(preview) = &page.phase {
                    let count = preview.lines.len();
                    if let Ok(line) = page.line_input.trim().parse::<usize>() {
                        if (1..=count).contains(&line) {
                            page.select_line(line);
                            page.matches.clear_active();
                            return self.reveal_file_preview_line();
                        }
                    }
                    page.notice = Some(format!("Choose a line from 1 to {count}."));
                }
            }
            Action::SelectLine(line) => {
                if let Phase::Ready(preview) = &page.phase {
                    if (1..=preview.lines.len()).contains(&line) {
                        page.select_line(line);
                    }
                }
            }
            Action::ToggleWrap => {
                page.wrap_enabled = !page.wrap_enabled;
            }
            Action::ToggleMarkdown => {
                page.markdown_rendered = !page.markdown_rendered;
                if page.markdown_rendered {
                    page.find_open = false;
                }
            }
            Action::ToggleFind => {
                page.find_open = !page.find_open;
                if page.find_open {
                    page.markdown_rendered = false;
                    return iced::widget::operation::focus(find_input_id(page.view_token));
                }
            }
            Action::EditFind(query) => {
                page.find_query = query.chars().take(256).collect();
                page.update_matches();
            }
            Action::SetMatchCase(case) => {
                page.match_case = case;
                page.update_matches();
            }
            Action::FindStep { previous } if page.find_open => {
                if let Some(hit) = page.matches.step(page.selected_line, previous) {
                    page.select_line(hit.line);
                    return self.reveal_file_preview_line();
                }
            }
            Action::Scrolled {
                x,
                y,
                viewport_height,
            } => {
                page.scroll_x = x.max(0.0);
                page.scroll_y = y.max(0.0);
                if viewport_height > 1.0 {
                    page.viewport_height = viewport_height;
                }
            }
            Action::SetZoom(zoom) => page.zoom = zoom,
            Action::ZoomIn => page.zoom = page.zoom.zoom_in(),
            Action::ZoomOut => page.zoom = page.zoom.zoom_out(),
            Action::ToggleCheckerboard => page.checkerboard = !page.checkerboard,
            _ => {}
        }
        Task::none()
    }

    fn preview_line_height(&self) -> f32 {
        self.chrome_font_size().max(12.0) + 5.0
    }

    fn reveal_file_preview_line(&mut self) -> Task<Message> {
        let row_height = self.preview_line_height();
        let font_size = self.chrome_font_size().max(12.0);
        let Some(page) = &mut self.file_preview.page else {
            return Task::none();
        };
        let Phase::Ready(preview) = &page.phase else {
            return Task::none();
        };
        let count = preview.lines.len();
        let Some(line) = page.selected_line.filter(|line| (1..=count).contains(line)) else {
            return Task::none();
        };
        let stride = row_height + sidebar::SIDEBAR_TREE_ROW_GAP;
        let viewport = page.viewport_height.max(stride);
        let max_offset = (count as f32 * stride - viewport).max(0.0);
        let centered = (line - 1) as f32 * stride - (viewport - stride) / 2.0;
        page.scroll_x = page.reveal_prefix().map_or(0.0, |prefix| {
            (source_text_width(&prefix, font_size) - 28.0).max(0.0)
        });
        page.scroll_y = centered.clamp(0.0, max_offset);
        self.restore_file_preview_scroll()
    }

    pub(crate) fn restore_file_preview_scroll(&self) -> Task<Message> {
        let Some(page) = self.file_preview.page.as_ref().filter(|page| {
            matches!(
                page.phase,
                Phase::Ready(Preview {
                    content: Content::Text(_),
                    ..
                })
            )
        }) else {
            return Task::none();
        };
        iced::widget::operation::scroll_to(
            source_scroll_id(page.view_token),
            scrollable::AbsoluteOffset {
                x: page.scroll_x,
                y: page.scroll_y,
            },
        )
    }

    pub(crate) fn file_preview_view(&self) -> Element<'_, Message> {
        let active = self.sessions.get(self.active).map(|session| session.id);
        #[cfg(target_os = "linux")]
        if let Some(notebook) = self.file_preview.notebook.view(active) {
            return notebook;
        }
        let Some(page) =
            self.file_preview.page.as_ref().filter(|page| {
                Some(page.session) == active && page.target.is_current(&self.sidebar)
            })
        else {
            return self.sidebar_files_view();
        };
        let event = |action| Message::FilePreviewAction(page.token, action);
        let chrome_size = self.chrome_font_size().max(11.0);
        let control = |label: &'static str, toggled: bool| {
            button(text(label).size(chrome_size - 0.5))
                .padding([4, 8])
                .style(preview_button_style(toggled))
        };
        let path = match &page.phase {
            Phase::Ready(preview) => preview.path.clone(),
            _ => page.target.base.join(&page.target.relative),
        };
        let filename = path
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_owned)
            .unwrap_or_else(|| "Preview".into());
        let source_pill = page.target.remote.as_ref().map_or_else(
            || "Local".to_string(),
            |remote| format!("Remote · {}", remote.label),
        );
        let header = row![
            text(filename)
                .size(chrome_size + 1.5)
                .color(Color::from_rgb8(238, 244, 255))
                .width(Length::Fill)
                .wrapping(text::Wrapping::None),
            preview_chip(source_pill, true, chrome_size - 2.0),
            control("Close", false).on_press(event(Action::Close)),
        ]
        .spacing(6)
        .align_y(iced::Alignment::Center);

        let mut body = column![header].spacing(6).padding(10);
        if matches!(page.phase, Phase::Confirm) {
            let exact = page.target.base.join(&page.target.relative);
            let mut disclosure =
                column![
                text("Confirm that the terminal reference belongs to this computer before reading.")
                    .size(chrome_size),
                text(display_path(&exact))
                    .size(chrome_size - 0.5)
                    .font(iced::Font::MONOSPACE)
                    .color(Color::from_rgb8(216, 228, 248)),
            ]
                .spacing(8);
            if let Some(location) = page.target.location {
                disclosure = disclosure.push(
                    text(location_label(location.line, location.column))
                        .size(chrome_size - 0.5)
                        .color(Color::from_rgb8(162, 186, 224)),
                );
            } else if let Some((file, line, column)) = &page.target.fallback {
                disclosure = disclosure.push(
                    text(format!(
                        "If this filename is missing, read {} ({})",
                        display_path(&page.target.base.join(file)),
                        location_label(*line, *column),
                    ))
                    .size(chrome_size - 0.5),
                );
            }
            disclosure = disclosure.push(
                button(text("Read local file").size(chrome_size))
                    .padding([5, 10])
                    .style(preview_button_style(true))
                    .on_press(event(Action::Confirm)),
            );
            if let Some(notice) = &page.notice {
                disclosure = disclosure.push(preview_banner(notice, true, chrome_size - 0.5));
            }
            let card = container(disclosure)
                .padding(10)
                .width(Length::Fill)
                .style(preview_confirm_card_style);
            return body.push(scrollable(card)).into();
        }

        let path_hint = text(sidebar::bound_sidebar_path_label(&path))
            .size(chrome_size - 1.5)
            .font(iced::Font::MONOSPACE)
            .color(Color::from_rgb8(142, 160, 188));
        let reading = self.file_preview.reader == Some((page.session, page.token));
        let mut details = column![iced::widget::tooltip(
            path_hint,
            text(display_path(&path)).size(11.5),
            iced::widget::tooltip::Position::Bottom,
        )]
        .spacing(4);
        if reading && matches!(page.phase, Phase::Ready(_)) {
            details = details.push(preview_banner("Reloading file…", false, chrome_size - 1.0));
        }
        if let Some(notice) = &page.notice {
            details = details.push(preview_banner(notice, true, chrome_size - 1.0));
        }
        body = body.push(details);

        match &page.phase {
            Phase::Reading => body
                .push(preview_banner("Reading file…", false, chrome_size))
                .into(),
            Phase::Failed(error) => {
                let body = body.push(control("Retry", false).on_press(event(Action::Reload)));
                if let Some(error) = error {
                    body.push(preview_banner(error, true, chrome_size - 0.5))
                        .into()
                } else {
                    body.into()
                }
            }
            Phase::Ready(preview) => {
                let lang = Language::detect(&preview.path);
                let mut tools = row![
                    control("Reload", false)
                        .on_press_maybe((!reading).then(|| event(Action::Reload))),
                    control("Copy path", false).on_press(event(Action::CopyPath)),
                ]
                .spacing(4);
                match &preview.content {
                    Content::Text(value) => {
                        let meta = row![
                            preview_chip(
                                lang.label(&preview.path).to_string(),
                                true,
                                chrome_size - 2.0
                            ),
                            preview_chip(format_byte_size(value.len()), false, chrome_size - 2.0),
                            preview_chip(
                                format!("{} lines", preview.lines.len()),
                                false,
                                chrome_size - 2.0
                            ),
                        ]
                        .spacing(4)
                        .wrap();
                        body = body.push(meta);

                        if !value.is_empty() {
                            if lang.is_markdown() {
                                tools = tools.push(
                                    control("Rendered", page.markdown_rendered)
                                        .on_press(event(Action::ToggleMarkdown)),
                                );
                            }
                            if !page.markdown_rendered {
                                tools = tools.push(
                                    control("Wrap", page.wrap_enabled)
                                        .on_press(event(Action::ToggleWrap)),
                                );
                            }
                        }
                        tools = tools
                            .push(control("Copy text", false).on_press(event(Action::CopyText)))
                            .push(control("Copy line", false).on_press_maybe(
                                page.selected_line_text().map(|_| event(Action::CopyLine)),
                            ));
                        body = body.push(tools.wrap());

                        if value.is_empty() {
                            return body
                                .push(
                                    text("Empty file")
                                        .size(chrome_size)
                                        .color(Color::from_rgb8(142, 160, 188)),
                                )
                                .into();
                        }
                        if page.markdown_rendered && lang.is_markdown() {
                            return body
                                .push(self.file_preview_markdown(value, chrome_size))
                                .height(Length::Fill)
                                .into();
                        }
                        let line_input = text_input("Line #", &page.line_input)
                            .size(chrome_size - 0.5)
                            .width(Length::Fixed(72.0))
                            .on_input(move |value| event(Action::EditLine(value)))
                            .on_submit(event(Action::Jump));
                        let navigation = row![
                            line_input,
                            control("Go", false).on_press(event(Action::Jump)),
                            control(
                                if page.find_open { "Hide find" } else { "Find" },
                                page.find_open
                            )
                            .on_press(event(Action::ToggleFind)),
                        ]
                        .spacing(4)
                        .wrap();
                        let mut search = column![navigation].spacing(4);
                        if page.find_open {
                            let available = !page.matches.is_empty();
                            let query = text_input("Find in file…", &page.find_query)
                                .id(find_input_id(page.view_token))
                                .size(chrome_size - 0.5)
                                .width(Length::Fixed(104.0))
                                .on_input(move |value| event(Action::EditFind(value)))
                                .on_submit(event(Action::FindStep { previous: false }));
                            search = search.push(
                                row![
                                    query,
                                    control("Prev", false).on_press_maybe(
                                        available
                                            .then(|| event(Action::FindStep { previous: true }))
                                    ),
                                    control("Next", false).on_press_maybe(
                                        available
                                            .then(|| event(Action::FindStep { previous: false }))
                                    ),
                                    checkbox(page.match_case)
                                        .label("Aa")
                                        .text_size(chrome_size - 1.0)
                                        .on_toggle(move |value| event(Action::SetMatchCase(value))),
                                ]
                                .spacing(4)
                                .wrap(),
                            );
                            if !page.find_query.is_empty() {
                                search = search.push(
                                    text(page.matches.status())
                                        .size(chrome_size - 1.5)
                                        .color(Color::from_rgb8(162, 184, 214)),
                                );
                            }
                        }
                        body.push(search)
                            .push(
                                text(source_status(page, preview.lines.len()))
                                    .size(chrome_size - 1.5)
                                    .color(Color::from_rgb8(142, 160, 188)),
                            )
                            .push(self.file_preview_source(page, preview, value, lang))
                            .height(Length::Fill)
                            .into()
                    }
                    Content::Image {
                        handle,
                        width,
                        height,
                    } => {
                        let ext = preview
                            .path
                            .extension()
                            .and_then(|s| s.to_str())
                            .map(|s| s.to_ascii_uppercase())
                            .unwrap_or_else(|| "IMAGE".into());
                        let meta = row![
                            preview_chip(ext, true, chrome_size - 2.0),
                            preview_chip(
                                format!("{width} × {height} pixels"),
                                false,
                                chrome_size - 2.0
                            ),
                        ]
                        .spacing(4)
                        .wrap();
                        let zoom = pick_list(
                            ImageZoom::OPTIONS.as_slice(),
                            Some(page.zoom),
                            move |zoom| event(Action::SetZoom(zoom)),
                        )
                        .text_size(chrome_size - 0.5);
                        let zoom_controls = row![
                            control("−", false).on_press(event(Action::ZoomOut)),
                            zoom,
                            control("+", false).on_press(event(Action::ZoomIn)),
                            control("Grid", page.checkerboard)
                                .on_press(event(Action::ToggleCheckerboard)),
                        ]
                        .spacing(4)
                        .wrap();
                        let image = iced::widget::image(handle.clone());
                        let image_body: Element<'_, Message> =
                            if let Some(scale) = page.zoom.scale() {
                                let scale = scale / self.scale_factor();
                                scrollable(
                                    image
                                        .width(*width as f32 * scale)
                                        .height(*height as f32 * scale),
                                )
                                .id(image_scroll_id(page.view_token, page.zoom))
                                .direction(both_axes())
                                .width(Length::Fill)
                                .height(Length::Fill)
                                .into()
                            } else {
                                container(
                                    image
                                        .width(Length::Fill)
                                        .height(Length::Fill)
                                        .content_fit(iced::ContentFit::ScaleDown),
                                )
                                .width(Length::Fill)
                                .height(Length::Fill)
                                .center_x(Length::Fill)
                                .center_y(Length::Fill)
                                .into()
                            };
                        let stage: Element<'_, Message> = if page.checkerboard {
                            stack![
                                canvas(CheckerboardCanvas)
                                    .width(Length::Fill)
                                    .height(Length::Fill),
                                image_body,
                            ]
                            .width(Length::Fill)
                            .height(Length::Fill)
                            .into()
                        } else {
                            image_body
                        };
                        let framed = container(stage)
                            .padding(4)
                            .width(Length::Fill)
                            .height(Length::Fill)
                            .style(preview_surface_style);
                        body.push(meta)
                            .push(tools.wrap())
                            .push(zoom_controls)
                            .push(framed)
                            .height(Length::Fill)
                            .into()
                    }
                }
            }
            Phase::Confirm => body.into(),
        }
    }

    fn file_preview_markdown(&self, value: &str, chrome_size: f32) -> Element<'_, Message> {
        let blocks = parse_markdown_blocks(value);
        let mut content = column![].spacing(6).padding(8);
        for block in blocks {
            match block {
                MdBlock::Heading {
                    level,
                    text: heading,
                } => {
                    let size = match level {
                        1 => chrome_size + 4.5,
                        2 => chrome_size + 2.5,
                        _ => chrome_size + 1.0,
                    };
                    content = content.push(
                        text(heading)
                            .size(size)
                            .color(Color::from_rgb8(240, 245, 255)),
                    );
                }
                MdBlock::Paragraph(body) => {
                    content = content.push(
                        text(body)
                            .size(chrome_size)
                            .color(Color::from_rgb8(204, 217, 236)),
                    );
                }
                MdBlock::Bullet(item) => {
                    content = content.push(
                        container(
                            text(format!("•  {item}"))
                                .size(chrome_size)
                                .color(Color::from_rgb8(204, 217, 236)),
                        )
                        .padding(iced::Padding::new(0.0).left(8.0)),
                    );
                }
                MdBlock::Ordered { marker, text: item } => {
                    content = content.push(
                        container(
                            text(format!("{marker}  {item}"))
                                .size(chrome_size)
                                .color(Color::from_rgb8(204, 217, 236)),
                        )
                        .padding(iced::Padding::new(0.0).left(8.0)),
                    );
                }
                MdBlock::Quote(quote) => {
                    content = content.push(
                        container(
                            text(quote)
                                .size(chrome_size - 0.5)
                                .color(Color::from_rgb8(170, 190, 216)),
                        )
                        .padding([5, 8])
                        .width(Length::Fill)
                        .style(preview_quote_style),
                    );
                }
                MdBlock::Code { lang, code } => {
                    let mut card = column![].spacing(4);
                    if !lang.is_empty() {
                        card = card.push(
                            text(lang)
                                .size(chrome_size - 2.0)
                                .color(Color::from_rgb8(126, 150, 186)),
                        );
                    }
                    card = card.push(
                        text(code)
                            .size(chrome_size - 0.5)
                            .font(iced::Font::MONOSPACE)
                            .color(Color::from_rgb8(204, 222, 248)),
                    );
                    content = content.push(
                        container(card)
                            .padding(8)
                            .width(Length::Fill)
                            .style(preview_code_block_style),
                    );
                }
                MdBlock::Rule => {
                    content = content.push(
                        container(Space::new().height(1.0).width(Length::Fill))
                            .style(preview_rule_style),
                    );
                }
            }
        }
        container(scrollable(content).height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(preview_surface_style)
            .into()
    }

    fn file_preview_source<'a>(
        &self,
        page: &'a Page,
        preview: &'a Preview,
        value: &'a str,
        lang: Language,
    ) -> Element<'a, Message> {
        let row_height = self.preview_line_height();
        let (start, count, pad_top, pad_bottom) = sidebar::sidebar_tree_window(
            page.scroll_y,
            page.viewport_height,
            preview.lines.len(),
            row_height,
        );
        let font_size = self.chrome_font_size().max(12.0);
        let digits = preview.lines.len().to_string().len().max(2);
        let active = page.matches.active();
        let token = page.token;
        let wrapping = if page.wrap_enabled {
            text::Wrapping::WordOrGlyph
        } else {
            text::Wrapping::None
        };
        let mut lines = column![Space::new().height(pad_top)];
        for index in start..start + count {
            let line = source_line(value, &preview.lines, index);
            let row = index + 1;
            let is_selected = page.selected_line == Some(row);
            let hits = if page.find_open {
                page.matches.hits(Some(row))
            } else {
                &[]
            };
            let gutter_color = if is_selected {
                Color::from_rgb8(255, 209, 122)
            } else {
                Color::from_rgb8(104, 122, 148)
            };
            let mut spans = vec![span(format!("{row:>digits$} │ ")).color(gutter_color)];
            let reported_col = page
                .reported_column_range(row, line)
                .filter(|_| hits.is_empty());
            push_highlighted_spans(&mut spans, line, lang, hits, active, reported_col);
            let label = rich_text::<(), Message, _, _>(spans)
                .size(font_size)
                .font(iced::Font::MONOSPACE)
                .wrapping(wrapping);
            let mut row_box = container(label)
                .padding(iced::Padding::new(0.0).left(4.0).right(18.0))
                .width(if page.wrap_enabled {
                    Length::Fill
                } else {
                    Length::Shrink
                })
                .align_y(iced::alignment::Vertical::Center);
            if !page.wrap_enabled {
                row_box = row_box.height(row_height + sidebar::SIDEBAR_TREE_ROW_GAP);
            }
            let styled = if is_selected {
                row_box.style(preview_selected_row_style)
            } else {
                row_box
            };
            lines = lines.push(
                mouse_area(styled)
                    .on_press(Message::FilePreviewAction(token, Action::SelectLine(row))),
            );
        }
        let scroll = scrollable(lines.push(Space::new().height(pad_bottom)))
            .id(source_scroll_id(page.view_token))
            .direction(both_axes())
            .width(Length::Fill)
            .height(Length::Fill)
            .on_scroll(move |viewport| {
                Message::FilePreviewAction(
                    token,
                    Action::Scrolled {
                        x: viewport.absolute_offset().x,
                        y: viewport.absolute_offset().y,
                        viewport_height: viewport.bounds().height,
                    },
                )
            });
        container(scroll)
            .padding(4)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(preview_surface_style)
            .into()
    }
}

fn clamp_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn push_highlighted_spans<'a>(
    spans: &mut Vec<iced::widget::text::Span<'a, (), iced::Font>>,
    line: &'a str,
    lang: Language,
    hits: &[crate::preview_navigation::Occurrence],
    active: Option<crate::preview_navigation::Occurrence>,
    reported_col: Option<Range<usize>>,
) {
    if line.is_empty() {
        return;
    }
    let tokens = tokenize_single_line(line, lang);
    let mut cursor = 0usize;
    let mut tok_idx = 0usize;
    let mut hit_idx = 0usize;
    let n = line.len();
    let default_fg = Color::from_rgb8(215, 226, 242);

    while cursor < n {
        while tok_idx < tokens.len() && tokens[tok_idx].range.end <= cursor {
            tok_idx += 1;
        }
        while hit_idx < hits.len() && clamp_char_boundary(line, hits[hit_idx].end) <= cursor {
            hit_idx += 1;
        }
        let active_hit = hits.get(hit_idx).and_then(|hit| {
            let hs = clamp_char_boundary(line, hit.start);
            let he = clamp_char_boundary(line, hit.end);
            (hs < he).then_some((hs, he, *hit))
        });
        let cur_tok = tokens.get(tok_idx);
        let col = reported_col.as_ref().filter(|r| r.end > cursor);

        let mut next = n;
        if let Some((hs, he, _)) = active_hit {
            next = next.min(if hs > cursor { hs } else { he });
        }
        if let Some(col_range) = col {
            next = next.min(if col_range.start > cursor {
                col_range.start
            } else {
                col_range.end
            });
        }
        if let Some(tok) = cur_tok {
            next = next.min(if tok.range.start > cursor {
                tok.range.start
            } else {
                tok.range.end
            });
        }
        next = clamp_char_boundary(line, next);
        if next <= cursor {
            break;
        }
        let chunk = &line[cursor..next];
        if let Some((_, _, hit)) = active_hit.filter(|(hs, he, _)| cursor >= *hs && next <= *he) {
            let [red, green, blue] = match_background(active == Some(hit));
            spans.push(
                span(chunk)
                    .background(Color::from_rgb8(red, green, blue))
                    .color(Color::from_rgb8(35, 23, 8)),
            );
        } else if col.is_some_and(|r| cursor >= r.start && next <= r.end) {
            spans.push(
                span(chunk)
                    .background(Color::from_rgb8(91, 166, 255))
                    .color(Color::from_rgb8(8, 24, 43)),
            );
        } else if let Some(tok) = cur_tok.filter(|t| cursor >= t.range.start && next <= t.range.end)
        {
            let [r, g, b] = tok.kind.rgb();
            spans.push(span(chunk).color(Color::from_rgb8(r, g, b)));
        } else {
            spans.push(span(chunk).color(default_fg));
        }
        cursor = next;
    }
}

fn preview_chip<'a>(label: String, accent: bool, size: f32) -> Element<'a, Message> {
    let fg = if accent {
        Color::from_rgb8(162, 198, 255)
    } else {
        Color::from_rgb8(169, 187, 214)
    };
    container(text(label).size(size).color(fg))
        .padding([2, 6])
        .style(move |_| container::Style {
            background: Some(
                if accent {
                    Color::from_rgb8(28, 45, 74)
                } else {
                    Color::from_rgb8(23, 36, 56)
                }
                .into(),
            ),
            border: iced::Border {
                color: if accent {
                    Color::from_rgb8(68, 100, 156)
                } else {
                    Color::from_rgb8(45, 62, 89)
                },
                width: 1.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        })
        .into()
}

fn preview_banner<'a>(message: &str, is_error: bool, size: f32) -> Element<'a, Message> {
    let fg = if is_error {
        Color::from_rgb8(255, 182, 198)
    } else {
        Color::from_rgb8(198, 214, 238)
    };
    container(text(message.to_owned()).size(size).color(fg))
        .padding([5, 8])
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: Some(
                if is_error {
                    Color::from_rgb8(46, 24, 34)
                } else {
                    Color::from_rgb8(22, 36, 58)
                }
                .into(),
            ),
            border: iced::Border {
                color: if is_error {
                    Color::from_rgb8(122, 54, 74)
                } else {
                    Color::from_rgb8(49, 72, 107)
                },
                width: 1.0,
                radius: 6.0.into(),
            },
            ..Default::default()
        })
        .into()
}

fn preview_button_style(
    active: bool,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    move |_, status| {
        let disabled = matches!(status, button::Status::Disabled);
        let hovered = matches!(status, button::Status::Hovered);
        let bg = if disabled {
            Color::from_rgb8(20, 31, 48)
        } else if active {
            Color::from_rgb8(40, 61, 111)
        } else if hovered {
            Color::from_rgb8(36, 57, 92)
        } else {
            Color::from_rgb8(24, 38, 59)
        };
        let border_color = if disabled {
            Color::from_rgb8(36, 51, 74)
        } else if active {
            Color::from_rgb8(92, 126, 240)
        } else if hovered {
            Color::from_rgb8(75, 109, 168)
        } else {
            Color::from_rgb8(48, 66, 95)
        };
        let text_color = if disabled {
            Color::from_rgb8(106, 126, 155)
        } else if active || hovered {
            Color::from_rgb8(244, 248, 255)
        } else {
            Color::from_rgb8(205, 219, 240)
        };
        button::Style {
            background: Some(bg.into()),
            text_color,
            border: iced::Border {
                color: border_color,
                width: 1.0,
                radius: 6.0.into(),
            },
            ..Default::default()
        }
    }
}

fn preview_surface_style(_theme: &iced::Theme) -> container::Style {
    container::Style {
        background: Some(Color::from_rgb8(10, 17, 29).into()),
        border: iced::Border {
            color: Color::from_rgb8(39, 55, 79),
            width: 1.0,
            radius: 7.0.into(),
        },
        ..Default::default()
    }
}

fn preview_selected_row_style(_theme: &iced::Theme) -> container::Style {
    container::Style {
        background: Some(Color::from_rgba8(64, 98, 168, 0.30).into()),
        border: iced::Border {
            radius: 3.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn preview_confirm_card_style(_theme: &iced::Theme) -> container::Style {
    container::Style {
        background: Some(Color::from_rgb8(27, 36, 51).into()),
        border: iced::Border {
            color: Color::from_rgb8(98, 82, 48),
            width: 1.0,
            radius: 8.0.into(),
        },
        ..Default::default()
    }
}

fn preview_quote_style(_theme: &iced::Theme) -> container::Style {
    container::Style {
        background: Some(Color::from_rgb8(18, 30, 48).into()),
        border: iced::Border {
            color: Color::from_rgb8(76, 112, 186),
            width: 1.0,
            radius: 5.0.into(),
        },
        ..Default::default()
    }
}

fn preview_code_block_style(_theme: &iced::Theme) -> container::Style {
    container::Style {
        background: Some(Color::from_rgb8(7, 13, 23).into()),
        border: iced::Border {
            color: Color::from_rgb8(40, 56, 82),
            width: 1.0,
            radius: 6.0.into(),
        },
        ..Default::default()
    }
}

fn preview_rule_style(_theme: &iced::Theme) -> container::Style {
    container::Style {
        background: Some(Color::from_rgb8(45, 62, 89).into()),
        ..Default::default()
    }
}

struct CheckerboardCanvas;

impl canvas::Program<Message> for CheckerboardCanvas {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: iced::Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let dark = Color::from_rgb8(26, 35, 48);
        let light = Color::from_rgb8(42, 54, 72);
        frame.fill_rectangle(iced::Point::ORIGIN, bounds.size(), dark);
        let cell = 10.0_f32;
        let cols = ((bounds.width / cell).ceil() as usize).min(200);
        let rows = ((bounds.height / cell).ceil() as usize).min(200);
        for r in 0..rows {
            for c in 0..cols {
                if (r + c) % 2 == 0 {
                    frame.fill_rectangle(
                        iced::Point::new(c as f32 * cell, r as f32 * cell),
                        iced::Size::new(cell, cell),
                        light,
                    );
                }
            }
        }
        vec![frame.into_geometry()]
    }
}

fn source_text_width(value: &str, font_size: f32) -> f32 {
    use iced::advanced::text::{Paragraph, Renderer, Shaping, Text, Wrapping};
    <iced::Renderer as Renderer>::Paragraph::with_text(Text {
        content: value,
        bounds: iced::Size::INFINITE,
        size: iced::Pixels(font_size),
        line_height: Default::default(),
        font: iced::Font::MONOSPACE,
        align_x: Default::default(),
        align_y: iced::alignment::Vertical::Top,
        shaping: Shaping::Advanced,
        wrapping: Wrapping::None,
    })
    .min_width()
}

fn source_status(page: &Page, count: usize) -> String {
    match page.selected_line {
        Some(line) if line > count => format!(
            "{} is outside this file · {count} lines",
            location_label(line, page.reported_column)
        ),
        Some(line) => format!(
            "{} · {count} lines",
            location_label(line, page.reported_column)
        ),
        None => format!("{count} lines"),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn reported_source_columns_are_one_based_unicode_characters() {
        let line = "a雪🗂z";
        assert_eq!(source_column(line, 1), Some(0..1));
        assert_eq!(source_column(line, 2), Some(1..4));
        assert_eq!(source_column(line, 3), Some(4..8));
        assert_eq!(source_column(line, 4), Some(8..9));
        assert_eq!(source_column(line, 0), None);
        assert_eq!(source_column(line, 5), None);
        assert_eq!(source_column("", 1), None);
    }

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "frost-preview-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn escape_events(
        physical_key: keyboard::key::Physical,
        repeat: bool,
    ) -> (keyboard::Event, keyboard::Event) {
        use keyboard::{key::Named, Event, Key, Location, Modifiers};
        let key = Key::Named(Named::Escape);
        (
            Event::KeyPressed {
                key: key.clone(),
                modified_key: key.clone(),
                physical_key,
                location: Location::Standard,
                modifiers: Modifiers::NONE,
                text: None,
                repeat,
            },
            Event::KeyReleased {
                key: key.clone(),
                modified_key: key,
                physical_key,
                location: Location::Standard,
                modifiers: Modifiers::NONE,
            },
        )
    }

    #[test]
    fn preview_escape_closes_only_on_its_own_release() {
        use keyboard::key::{Code, Physical};
        let mut panel = Panel {
            keyboard_owner: Some(KeyboardOwner {
                window: iced::window::Id::unique(),
                attachment: crate::terminal_attachment::TerminalViewAttachment::new(1).ticket(),
                view_token: 1,
            }),
            ..Panel::default()
        };
        let (press, release) = escape_events(Physical::Code(Code::Escape), false);
        let (repeat, _) = escape_events(Physical::Code(Code::Escape), true);
        let (_, other_release) = escape_events(Physical::Code(Code::KeyA), false);
        assert_eq!(panel.route_escape(&press, true), EscapeAction::Pass);
        assert_eq!(panel.route_escape(&release, false), EscapeAction::Pass);
        assert_eq!(panel.route_escape(&repeat, false), EscapeAction::Consume);
        assert_eq!(panel.route_escape(&release, false), EscapeAction::Pass);
        assert_eq!(panel.route_escape(&press, false), EscapeAction::Consume);
        assert_eq!(panel.route_escape(&repeat, false), EscapeAction::Consume);
        assert_eq!(
            panel.route_escape(&other_release, false),
            EscapeAction::Pass
        );
        assert_eq!(panel.route_escape(&release, false), EscapeAction::Close);
        assert_eq!(panel.route_escape(&press, false), EscapeAction::Consume);
        assert!(panel.release_keyboard());
        assert_eq!(panel.route_escape(&press, false), EscapeAction::Consume);
        assert_eq!(panel.route_escape(&repeat, false), EscapeAction::Consume);
        assert_eq!(panel.route_escape(&release, false), EscapeAction::Consume);
        assert_eq!(panel.route_escape(&press, false), EscapeAction::Pass);
    }

    #[test]
    fn request_identity_rejects_stale_closed_and_foreign_session_results() {
        assert!(accepts_request(Some((1, 2)), (1, 2), Some(1)));
        assert!(!accepts_request(Some((1, 3)), (1, 2), Some(1)));
        assert!(!accepts_request(None, (1, 2), Some(1)));
        assert!(!accepts_request(Some((1, 2)), (1, 2), Some(2)));
        assert!(!accepts_request(Some((1, 2)), (2, 2), Some(2)));
    }

    #[test]
    fn notebook_reads_a_selected_regular_file_and_rejects_a_redirect_or_over_limit_file() {
        let fixture = Fixture::new();
        let note = fixture.0.join("selected.jtnb.md");
        std::fs::write(&note, "Notebook data\n").unwrap();
        assert_eq!(read_tree_notebook(&note).unwrap(), "Notebook data\n");
        let redirect = fixture.0.join("alias.jtnb.md");
        symlink(&note, &redirect).unwrap();
        assert!(read_tree_notebook(&redirect).is_err());
        std::fs::File::create(&note)
            .unwrap()
            .set_len(jterm_core::notebook::MAX_LOCAL_NOTEBOOK_BYTES as u64 + 1)
            .unwrap();
        assert!(read_tree_notebook(&note).is_err());
    }
    #[test]
    fn stale_completion_cannot_release_a_different_read_or_reopen_a_closed_preview() {
        let mut panel = Panel {
            reader: Some((1, 5)),
            ..Panel::default()
        };
        panel.close();
        assert!(panel.accept_completion(1, 4, Some(1)).is_none());
        assert_eq!(panel.reader, Some((1, 5)));
        assert!(panel.accept_completion(1, 5, Some(1)).is_none());
        assert!(panel.reader.is_none());
        assert!(panel.page.is_none());
    }

    #[test]
    fn utf8_signature_is_only_allowed_once_at_start_of_text_content() {
        let f = Fixture::new();
        for name in ["note.md", "app.tsx"] {
            std::fs::write(f.0.join(name), "\u{feff}first\r\nsecond\n").unwrap();
            let preview = load(&format!("{name}:2"), &f.0).unwrap();
            let Content::Text(text) = &preview.content else {
                panic!("expected text")
            };
            assert_eq!(text, "first\r\nsecond\n");
            assert_eq!(source_line(text, &preview.lines, 1), "second");
        }
        for body in ["\u{feff}", "plain text"] {
            std::fs::write(f.0.join("note.md"), body).unwrap();
            assert!(matches!(load("note.md", &f.0).unwrap().content,
                Content::Text(text) if text == body.strip_prefix('\u{feff}').unwrap_or(body)));
        }
        for body in [
            "\u{feff}\u{feff}text",
            "a\u{feff}b",
            "\u{feff}a\u{202e}b",
            "\u{feff}a\0b",
        ] {
            std::fs::write(f.0.join("note.md"), body).unwrap();
            assert!(load("note.md", &f.0).is_err());
        }
        std::fs::write(f.0.join("\u{feff}note.md"), "text").unwrap();
        assert!(load("\u{feff}note.md", &f.0).is_err());
        let mut oversized = vec![b'a'; 64 * 1024];
        oversized.splice(..0, [0xef, 0xbb, 0xbf]);
        std::fs::write(f.0.join("note.md"), oversized).unwrap();
        assert!(load("note.md", &f.0).unwrap_err().contains("64 KiB"));
    }

    #[test]
    fn source_text_is_static_and_source_locations_are_supported() {
        let f = Fixture::new();
        std::fs::write(f.0.join("app.tsx"), "<script>do_not_execute()</script>").unwrap();
        let p = load("app.tsx:2:3", &f.0).unwrap();
        assert!(
            matches!(p.content, Content::Text(ref s) if s == "<script>do_not_execute()</script>")
        );
        std::fs::write(f.0.join("note.md"), "[link](https://example.org)").unwrap();
        assert!(matches!(
            load("note.md", &f.0).unwrap().content,
            Content::Text(_)
        ));
    }
    #[test]
    fn indexed_source_preserves_exact_colon_names_and_requested_coordinates() {
        let f = Fixture::new();
        std::fs::write(
            f.0.join("app.tsx"),
            "first\n界é\nthird\nfourth\nfifth\nsixth",
        )
        .unwrap();
        let p = load("app.tsx:2:99", &f.0).unwrap();
        assert_eq!(p.location, Some((2, Some(99))));
        let Content::Text(text) = &p.content else {
            panic!("expected text")
        };
        assert_eq!(source_line(text, &p.lines, 1), "界é");
        assert_eq!(source_line(text, &p.lines, 5), "sixth");
        let outside = load("app.tsx:999", &f.0).unwrap();
        assert_eq!(outside.location, Some((999, None)));
        assert_eq!(outside.lines.len(), 6);
        for suffix in ["0", "2:0", "184467440737095516160", "2:bad"] {
            assert!(load(&format!("app.tsx:{suffix}"), &f.0).is_err());
        }
        std::fs::write(f.0.join("app.tsx:2:99"), "literal filename").unwrap();
        let exact = load("app.tsx:2:99", &f.0).unwrap();
        assert!(exact.location.is_none());
        let location = Some(SourceLocation {
            line: 2,
            column: Some(99),
        });
        let outside = ReadTarget::reference("app.tsx", &f.0, location)
            .unwrap()
            .load()
            .unwrap();
        assert_eq!(outside.path, f.0.join("app.tsx"));
        assert_eq!(outside.location, Some((2, Some(99))));
        assert!(ReadTarget::reference("app.tsx:5", &f.0, location)
            .unwrap()
            .load()
            .is_err());
        assert!(ReadTarget::tree_file(&f.0.join("app.tsx:5"))
            .unwrap()
            .load()
            .is_err());
    }

    #[test]
    fn indexed_source_preserves_empty_eof_lines_and_crlf() {
        let f = Fixture::new();
        for (body, line, expected) in [
            ("", 1, ""),
            ("first\n", 2, ""),
            ("first\r\nsecond\r\n", 2, "second"),
        ] {
            std::fs::write(f.0.join("note.md"), body).unwrap();
            let preview = load(&format!("note.md:{line}"), &f.0).unwrap();
            let Content::Text(text) = &preview.content else {
                panic!("expected text")
            };
            assert_eq!(source_line(text, &preview.lines, line - 1), expected);
        }
    }

    #[test]
    fn source_location_fallback_requires_missing_final_file() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new();
        std::fs::write(f.0.join("app.tsx"), "source").unwrap();
        assert_eq!(
            load("app.tsx:2:3", &f.0).unwrap().location,
            Some((2, Some(3)))
        );
        let exact = f.0.join("app.tsx:2");
        symlink("app.tsx", &exact).unwrap();
        assert!(
            load("app.tsx:2", &f.0).is_err(),
            "a refused symlink must not select another file"
        );
        std::fs::remove_file(&exact).unwrap();
        std::fs::create_dir(&exact).unwrap();
        assert!(
            load("app.tsx:2", &f.0).is_err(),
            "a directory must not select another file"
        );
        std::fs::remove_dir(&exact).unwrap();
        std::fs::write(&exact, "exact").unwrap();
        assert!(load("app.tsx:2", &f.0).unwrap().location.is_none());
        std::fs::set_permissions(&exact, std::fs::Permissions::from_mode(0o0)).unwrap();
        if unsafe { libc::geteuid() } != 0 {
            assert!(
                load("app.tsx:2", &f.0).is_err(),
                "permission denial must not select another file"
            );
        }
        assert!(
            !OpenError::component(std::io::Error::from_raw_os_error(libc::EACCES), true)
                .missing_final_component
        );
        assert!(
            !open_regular(&f.0, Path::new("missing/app.tsx:2"))
                .unwrap_err()
                .missing_final_component
        );
        std::fs::set_permissions(&exact, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(load("missing/app.tsx:2", &f.0).is_err());
    }

    #[test]
    fn rejects_escape_symlink_directory_and_fifo_without_reading() {
        let f = Fixture::new();
        std::fs::write(f.0.join("safe"), "ok").unwrap();
        symlink(f.0.join("safe"), f.0.join("alias")).unwrap();
        symlink(&f.0, f.0.join("dir_alias")).unwrap();
        let fifo = std::ffi::CString::new(f.0.join("fifo").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        for p in [
            "../outside",
            "/etc/passwd",
            "alias",
            "dir_alias/safe",
            "fifo",
            ".",
        ] {
            assert!(load(p, &f.0).is_err(), "{p}");
        }
        assert!(load("safe", Path::new("relative")).is_err());
        assert!(load("safe", Path::new("/tmp/\u{202e}spoof")).is_err());
    }
    #[test]
    fn rejects_oversized_binary_and_control_text() {
        let f = Fixture::new();
        for (name, bytes) in [
            ("big.txt", vec![b'a'; 65537]),
            ("bad.txt", vec![0xff]),
            ("escape.txt", b"\x1b[31m".to_vec()),
            ("bidi.txt", "\u{202e}spoof".as_bytes().to_vec()),
        ] {
            std::fs::write(f.0.join(name), bytes).unwrap();
            assert!(load(name, &f.0).is_err());
        }
        let huge = std::fs::File::create(f.0.join("huge.png")).unwrap();
        huge.set_len(BYTE_LIMIT + 1).unwrap();
        assert!(load("huge.png", &f.0).is_err());
    }
    #[test]
    fn decodes_small_png_without_loading_remote_resources() {
        let f = Fixture::new();
        image::RgbaImage::new(2, 3)
            .save(f.0.join("image.png"))
            .unwrap();
        assert!(matches!(
            load("image.png", &f.0).unwrap().content,
            Content::Image { .. }
        ));
        image::RgbaImage::new(4097, 1)
            .save(f.0.join("wide.png"))
            .unwrap();
        assert!(load("wide.png", &f.0).is_err());
    }
}
