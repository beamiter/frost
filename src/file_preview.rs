//! Read-only, bounded previews bound to their original local or remote source.
use crate::codex_document;
use crate::preview_navigation::{match_background_themed, ImageZoom, SourceMatches, QUERY_LIMIT};
use crate::preview_syntax::{
    extract_outline, format_byte_size, parse_markdown_blocks, parse_markdown_inlines,
    precompute_line_states, tokenize_line_stateful, Language, LineLexState, MdBlock, MdInline,
    OutlineItem,
};
use crate::search::FindMove;
use crate::{native_shell::InspectorTab, remote_fs, sidebar, Frost, Message, ToastKind};
use iced::advanced::widget::{self, operation, Id, Operation};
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
use std::sync::Arc;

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
    document: Option<DocumentPage>,
    use_cjk_font: bool,
    table: bool,
}

// Keep glyph choice and table-only width corrections together so column
// navigation measures the same runs the preview paints.
#[derive(Debug, Clone, Copy)]
struct SourceFont {
    face: iced::Font,
    table: bool,
}

#[derive(Debug, Clone)]
struct DocumentPage {
    label: String,
    index: usize,
    pages: usize,
}

impl Preview {
    fn new(
        path: PathBuf,
        content: Content,
        location: Option<(usize, Option<usize>)>,
        document: Option<DocumentPage>,
    ) -> Self {
        let mut lines = Vec::new();
        let mut use_cjk_font = false;
        let mut table = false;
        if let Content::Text(value) = &content {
            // Archive tables share a suffix across ZIP, TAR, CBZ and
            // other package types, including continuation pages.
            table = document.as_ref().is_some_and(|doc| {
                doc.label.ends_with(" · bytes / name")
                    || matches!(
                        doc.label.split_whitespace().next(),
                        Some(
                            "CSV"
                                | "TSV"
                                | "TAB"
                                | "PSV"
                                | "XLSX"
                                | "XLSM"
                                | "XLTX"
                                | "XLTM"
                                | "ODS"
                                | "SQLite"
                        )
                    )
            });
            // A generic face can cause a font database search at each CJK
            // break opportunity. Keep its metrics for short snippets and
            // occasional comments, but switch after a few lines of prose.
            // Tables rely on matching column widths even for a single cell.
            const CJK_THRESHOLD: usize = 128;
            let threshold = if table { 1 } else { CJK_THRESHOLD };
            use_cjk_font = !value.is_ascii()
                && value
                    .chars()
                    .filter(|&c| {
                        matches!(c as u32,
                            0x3040..=0x30ff | 0x3400..=0x9fff | 0xac00..=0xd7af |
                            0xf900..=0xfaff | 0x20000..=0x2fa1f
                        )
                    })
                    .nth(threshold - 1)
                    .is_some();
            lines.push(0);
            lines.extend(value.match_indices('\n').map(|(offset, _)| offset + 1));
        }
        Self {
            path,
            content,
            location,
            lines,
            document,
            use_cjk_font,
            table,
        }
    }

    // Keep advanced shaping and its missing-glyph fallback. Use the same
    // primary font for the gutter, cells, highlight runs and jump metrics.
    fn source_font(&self, cjk_mono: Option<iced::Font>) -> SourceFont {
        // Fontconfig can time out while building a cold desktop cache.
        // Share the editor's cached coverage check before falling back.
        let face = if self.use_cjk_font {
            cjk_mono.unwrap_or_else(|| {
                crate::terminal_view::native_editor_glyph_font(
                    iced::Font::MONOSPACE,
                    "中",
                    false,
                    false,
                )
            })
        } else {
            iced::Font::MONOSPACE
        };
        SourceFont {
            face,
            table: self.table,
        }
    }

    fn document(path: PathBuf, index: usize) -> Result<Self, String> {
        let (index, raw) = match codex_document::load_current(&path, index) {
            Ok(result) => result,
            // Keep the built-in, bounded PNG/JPEG decoder available when
            // optional desktop codecs are missing.
            Err(error) if index == 0 && preview_format(&path).0 => {
                let target = ReadTarget::tree_file(&path)?;
                let file = open_regular(&target.base, &target.relative).map_err(|e| e.message)?;
                return read_preview(file, path, None).map_err(|_| error);
            }
            Err(error) => return Err(error),
        };
        let content = match raw.content {
            codex_document::Content::Text(text) => Content::Text(text),
            codex_document::Content::Image {
                width,
                height,
                rgba,
            } => Content::Image {
                handle: iced::widget::image::Handle::from_rgba(width, height, rgba),
                width,
                height,
            },
        };
        let document = DocumentPage {
            label: raw.label,
            index,
            pages: raw.pages,
        };
        Ok(Self::new(path, content, None, Some(document)))
    }

    fn extracted(&self) -> bool {
        self.document.as_ref().is_some_and(|d| d.label != "Source")
    }

    fn language(&self) -> Language {
        if self
            .document
            .as_ref()
            .is_some_and(|doc| !doc.label.starts_with("Source") && doc.label != "JSON")
        {
            Language::Plain
        } else {
            Language::detect(&self.path)
        }
    }
}

fn positive_number(value: &str) -> Option<usize> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse::<usize>().ok().filter(|value| *value > 0)
}

/// Source coordinates are one-based. Invalid/overflowing coordinates never
/// influence path resolution or allocate a padding buffer.
fn source_location(path: &str) -> Option<(&str, usize, Option<usize>)> {
    let (prefix, last) = path.rsplit_once(':')?;
    let last = positive_number(last)?;
    match prefix.rsplit_once(':') {
        Some((path, line)) if line.bytes().all(|b| b.is_ascii_digit()) => {
            Some((path, positive_number(line)?, Some(last)))
        }
        _ => Some((prefix, last, None)),
    }
}

fn line_jump_input(raw: &str) -> String {
    // A clipped paste must not turn into a different valid destination.
    // The visible ellipsis and escaped control characters fail parsing.
    crate::review_text::visible_bounded_chars(raw, 128, 32)
}

// Keep invalid edits visible. Dropping the last character of a paste
// could otherwise navigate to a previously valid page on Enter.
fn page_jump_input(raw: &str) -> String {
    crate::review_text::visible_bounded_chars(raw, 128, 32)
        .chars()
        .map(|c| match c {
            '０'..='９' | '＄' | '％' | '＃' | '．' | '＋' | '－' | '：' => {
                char::from_u32(c as u32 - 0xfee0).unwrap()
            }
            _ => c,
        })
        .collect()
}

// User-visible page numbers are one-based. Use the queued destination
// as the origin for another relative turn while a page is decoding.
fn page_jump_target(input: &str, current: usize, pages: usize) -> Option<usize> {
    let number = |s: &str| {
        (!s.is_empty() && s.len() <= 5 && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<usize>().ok())
            .flatten()
    };
    let target = if input == "$" {
        pages
    } else if let Some(offset) = input.strip_prefix(".+") {
        current.checked_add(number(offset).filter(|&n| n > 0)?)?
    } else if let Some(offset) = input.strip_prefix(".-") {
        current.checked_sub(number(offset).filter(|&n| n > 0)?)?
    } else if let Some(percent) = input.strip_suffix('%') {
        let percent = number(percent).filter(|&n| n <= 100)?;
        pages.checked_mul(percent)?.div_ceil(100).max(1)
    } else {
        number(input)?
    };
    (1..=pages).contains(&target).then_some(target)
}

fn strip_line_marker(input: &str) -> &str {
    input
        .strip_prefix("#L")
        .or_else(|| input.strip_prefix("#l"))
        .or_else(|| input.strip_prefix(['L', 'l']))
        .unwrap_or(input)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectedColumn {
    Reported(usize),
    Entered(usize),
}

/// One-based, inclusive source lines. Retain the original anchor even when
/// Shift+click crosses it. Display and copy always follow document order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LineSelection {
    anchor: usize,
    extent: usize,
}

// A position in extracted text must never be mistaken for a source path.
enum LocationTarget<'a> {
    File(&'a str, LineSelection),
    Document(usize, Option<LineSelection>),
}

impl LineSelection {
    fn single(line: usize) -> Self {
        Self {
            anchor: line,
            extent: line,
        }
    }

    fn first(self) -> usize {
        self.anchor.min(self.extent)
    }

    fn last(self) -> usize {
        self.anchor.max(self.extent)
    }

    fn fits(self, count: usize) -> bool {
        self.first() > 0 && self.last() <= count
    }

    fn multiple(self) -> bool {
        self.anchor != self.extent
    }

    fn text<'a>(self, source: &'a str, offsets: &[usize]) -> Option<&'a str> {
        if source.is_empty() || !self.fits(offsets.len()) {
            return None;
        }
        // Preserve separators inside the selection, including CRLF. Only
        // the final selected line omits its terminator, just like Copy line.
        let last = self.last() - 1;
        let end = offsets[last] + source_line(source, offsets, last).len();
        Some(&source[offsets[self.first() - 1]..end])
    }
}

fn line_jump_target(
    input: &str,
    selected: Option<usize>,
    count: usize,
) -> Result<LineSelection, String> {
    if count == 0 {
        return Err("No source lines to jump to.".into());
    }
    let input = input.trim();
    let invalid =
        || format!("Choose lines within 1 to {count}. Try 1:2, 1-3, #L1-L3, $, .+N or .-N.");
    let target = if input == "$" {
        Some(count)
    } else if let Some(offset) = input
        .strip_prefix(".+")
        .or_else(|| input.strip_prefix(".-"))
    {
        let offset = positive_number(offset).ok_or_else(invalid)?;
        let current = selected
            .filter(|line| (1..=count).contains(line))
            .ok_or("Select a line before using .+N or .-N.")?;
        if input.starts_with(".+") {
            current.checked_add(offset)
        } else {
            current.checked_sub(offset)
        }
    } else if let Some(number) = input.strip_prefix('+') {
        // +42 was already accepted as an absolute line by usize::from_str.
        positive_number(number)
    } else {
        let digits = strip_line_marker(input);
        if let Some((first, last)) = digits.split_once('-') {
            let last = last.strip_prefix(['L', 'l']).unwrap_or(last);
            let range = LineSelection {
                anchor: positive_number(first).ok_or_else(invalid)?,
                extent: positive_number(last).ok_or_else(invalid)?,
            };
            // Typed links must still be ordered, unlike a mouse gesture.
            return (range.anchor <= range.extent && range.fits(count))
                .then_some(range)
                .ok_or_else(invalid);
        }
        positive_number(digits)
    };
    target
        .map(LineSelection::single)
        .filter(|selection| selection.fits(count))
        .ok_or_else(invalid)
}

// A document jump is parsed before the target text is available. Validate
// the coordinates against the decoded page before changing the visit trail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceJump {
    Lines(LineSelection),
    Column { row: usize, column: usize },
    Last,
}

impl SourceJump {
    fn parse(input: &str, selected: Option<usize>, count: usize) -> Result<Self, String> {
        let input = input.trim();
        if input == "$" {
            return Ok(Self::Last);
        }
        if let Some((row, column)) = input.split_once(':') {
            let invalid = || "Use line:column, e.g. 12:5.".to_string();
            return Ok(Self::Column {
                row: positive_number(strip_line_marker(row)).ok_or_else(invalid)?,
                column: positive_number(column).ok_or_else(invalid)?,
            });
        }
        line_jump_target(input, selected, count).map(Self::Lines)
    }

    fn validate(self, preview: &Preview) -> Result<LineSelection, String> {
        let Content::Text(source) = &preview.content else {
            return Err("This page is an image. Enter just its page number.".into());
        };
        let count = preview.lines.len();
        let selection = match self {
            Self::Lines(lines) => lines,
            Self::Last => LineSelection::single(count),
            Self::Column { row, .. } => LineSelection::single(row),
        };
        if !selection.fits(count) {
            return Err(format!("Choose lines within 1 to {count}."));
        }
        if let Self::Column { row, column } = self {
            let line = source_line(source, &preview.lines, row - 1);
            if line.is_empty() {
                return Err(format!(
                    "Line {row} is empty. Enter {row} without a column."
                ));
            }
            if source_column(line, column).is_none() {
                return Err(format!(
                    "Line {row} has columns 1 to {}.",
                    line.chars().count()
                ));
            }
        }
        Ok(selection)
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

/// Lexical only. Listing an App Server reference never authorizes a file read.
/// Keep the original target for the inspector's exact-name / line fallback.
pub(crate) fn codex_project_reference(root: &Path, raw: &str) -> Option<String> {
    if root.parent().is_none()
        || root
            .components()
            .any(|part| part == Component::ParentDir || part.as_os_str() == ".git")
        || root.to_str().is_none_or(|value| {
            value
                .chars()
                .any(jterm_core::review_input::is_terminal_visual_spoofing_character)
        })
        || raw.len() > 2048
        || raw.starts_with("//")
        || raw.contains(['\\', '?', '#', '%', '\u{fffd}', '\u{2028}', '\u{2029}'])
        || raw
            .chars()
            .any(jterm_core::review_input::is_terminal_visual_spoofing_character)
    {
        return None;
    }
    let path = source_location(raw).map_or(raw, |(path, _, _)| path);
    if path.contains(':') || path.ends_with('/') || path.ends_with("/.") {
        return None;
    }
    let relative = relative_path(path, root).ok()?;
    if Path::new(path).components().any(|part| {
        part == Component::ParentDir
            || part.as_os_str() == ".git"
            || part.as_os_str().to_str().is_none_or(|s| s.trim() != s)
    }) {
        return None;
    }
    let name = relative.into_os_string().into_string().ok()?;
    (!name.starts_with('~')).then_some(name)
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
    codex_scope: Option<iced::widget::Id>,
    // Only an explicit local Codex request may opt into document decoding.
    document_page: Option<usize>,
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
            codex_scope: None,
            document_page: None,
        })
    }

    fn codex_reference(path: &str, root: &Path, scope: iced::widget::Id) -> Result<Self, String> {
        codex_project_reference(root, path).ok_or("Choose a safe Codex project reference")?;
        let mut target = Self::reference(path, root, None)?;
        target.codex_scope = Some(scope);
        // Preserve the exact-name first, missing-final-component fallback
        // for references with line numbers. Documents use literal paths.
        if target.fallback.is_none() && codex_document::prefers_document(&target.relative) {
            target.document_page = Some(0);
        }
        Ok(target)
    }

    fn codex_document(path: &Path) -> Result<Self, String> {
        let mut target = Self::tree_file(path)?;
        target.document_page = Some(0);
        Ok(target)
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
            codex_scope: None,
            document_page: None,
        })
    }

    fn is_current(
        &self,
        sidebar: &sidebar::Sidebar,
        codex: Option<&crate::codex_workspace::Panel>,
    ) -> bool {
        self.remote.as_ref().is_none_or(|remote| {
            sidebar.accepts_generation(remote.generation) && !sidebar.location_change_pending()
        }) && self.codex_scope.as_ref().is_none_or(|scope| {
            codex.and_then(|panel| panel.preview_scope(&self.base)) == Some(scope)
        })
    }

    fn load(self) -> Result<Preview, String> {
        let Self {
            base,
            mut relative,
            fallback,
            location,
            remote,
            codex_scope,
            document_page,
        } = self;
        if let Some(remote) = remote {
            let path = base.join(relative);
            let (image, limit, _) = preview_format(&path);
            let bytes = remote_fs::read_preview(&remote.host, &path, limit as usize)
                .map_err(|error| error.to_string())?;
            return decode_preview(bytes, path, None, image);
        }
        if let Some(index) = document_page {
            return Preview::document(base.join(relative), index);
        }
        let mut location = location.map(|location| (location.line, location.column));
        // A project directory or an ancestor can be replaced while the
        // confirmation card is open. Check every component from the root,
        // including on reload and when falling back to a source location.
        let open = |relative: &Path| {
            if codex_scope.is_some() {
                let target = Self::tree_file(&base.join(relative)).map_err(OpenError::rejected)?;
                open_regular(&target.base, &target.relative)
            } else {
                open_regular(&base, relative)
            }
        };
        let file = match open(&relative) {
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
                open(&relative).map_err(|error| error.message)?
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

/// The IDE hands paths to the App Server. Pin and check the local file on
/// explicit addition, then compare its identity again just before handoff.
#[derive(PartialEq, Eq)]
pub(crate) struct WorkspaceImage {
    pub(crate) path: String,
    identity: (u64, u64, u64, i64, i64),
}

impl WorkspaceImage {
    pub(crate) fn check(root: &Path, raw: &str) -> Result<Self, String> {
        use std::os::unix::fs::MetadataExt;

        if root.parent().is_none()
            || raw.trim() != raw
            || raw.ends_with('/')
            || raw.len() > 2048
            || raw.starts_with('~')
            || Path::new(raw)
                .components()
                .any(|part| part == Component::ParentDir || part.as_os_str() == ".git")
        {
            return Err("请选择当前项目内的图片".into());
        }
        let relative = relative_path(raw, root)?;
        let full = root.join(relative);
        let expected = match full
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("png") => image::ImageFormat::Png,
            Some("jpg" | "jpeg") => image::ImageFormat::Jpeg,
            Some("gif") => image::ImageFormat::Gif,
            Some("webp") => image::ImageFormat::WebP,
            _ => return Err("仅支持 PNG、JPEG、GIF 和 WebP 图片".into()),
        };
        // Walk from / so even a replacement of the project root by a symlink
        // cannot redirect the existing no-follow inspector.
        let target = ReadTarget::tree_file(&full)?;
        let file = open_regular(&target.base, &target.relative).map_err(|e| e.message)?;
        let meta = file.metadata().map_err(|e| e.to_string())?;
        if meta.len() > BYTE_LIMIT {
            return Err("每张图片不能超过 2 MiB".into());
        }
        let reader = image::ImageReader::new(std::io::BufReader::new(file))
            .with_guessed_format()
            .map_err(|e| e.to_string())?;
        if reader.format() != Some(expected) {
            return Err("文件内容与图片格式不符".into());
        }
        let (width, height) = reader.into_dimensions().map_err(|e| e.to_string())?;
        if width == 0 || height == 0 {
            return Err("图片尺寸无效".into());
        }
        Ok(Self {
            path: full
                .to_str()
                .filter(|path| path.len() <= 2048)
                .ok_or("图片路径太长")?
                .into(),
            identity: (
                meta.dev(),
                meta.ino(),
                meta.len(),
                meta.ctime(),
                meta.ctime_nsec(),
            ),
        })
    }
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
    Ok(Preview::new(path, content, location, None))
}

// Ctrl+Up/Down ship as terminal scroll shortcuts. While Find owns the
// keyboard these are contextual. Any different configured action wins.
fn preview_motion_available(
    bindings: &crate::keybindings::KeyBindings,
    movement: FindMove,
) -> bool {
    use crate::keybindings::Command::{TerminalScrollDown, TerminalScrollUp};
    match movement {
        FindMove::PreviousRow => matches!(
            bindings.get_command("ctrl+up"),
            None | Some(TerminalScrollUp)
        ),
        FindMove::NextRow => matches!(
            bindings.get_command("ctrl+down"),
            None | Some(TerminalScrollDown)
        ),
        FindMove::First => bindings.get_command("ctrl+home").is_none(),
        FindMove::Last => bindings.get_command("ctrl+end").is_none(),
        FindMove::Previous | FindMove::Next => false, // F3 stays with the preview window.
    }
}

fn preview_find_motion(
    bindings: &crate::keybindings::KeyBindings,
    event: &keyboard::Event,
) -> Option<Action> {
    let keyboard::Event::KeyPressed {
        key,
        modified_key,
        location,
        modifiers,
        ..
    } = event
    else {
        return None;
    };
    if *modifiers != keyboard::Modifiers::CTRL {
        return None;
    }
    let key = crate::find_focus::shortcut_key(key, modified_key, *location);
    let movement = crate::find_focus::find_move(key, *modifiers)?;
    if preview_motion_available(bindings, movement) {
        Some(Action::FindNavigate(movement))
    } else {
        // The editor would otherwise swallow custom pane/tab Home and End.
        crate::search_workspace_navigation_command(bindings, key, *modifiers)
            .map(Action::WorkspaceNavigation)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HitCopy {
    Current,
    All,
}

impl HitCopy {
    fn binding(self) -> &'static str {
        match self {
            Self::Current => "ctrl+y",
            Self::All => "ctrl+shift+alt+y",
        }
    }

    fn shortcut(self) -> &'static str {
        match self {
            Self::Current => "Ctrl+Y · Copy active match",
            Self::All => "Ctrl+Alt+Shift+Y · Copy all matches",
        }
    }
}

fn preview_hit_shortcut(
    bindings: &crate::keybindings::KeyBindings,
    page: &Page,
    event: &keyboard::Event,
) -> Option<Action> {
    use crate::search::FindCopy;
    let keyboard::Event::KeyPressed { key, modifiers, .. } = event else {
        return None;
    };
    let part = match crate::find_focus::find_copy_chord(key, *modifiers)? {
        FindCopy::Match => HitCopy::Current,
        FindCopy::Matches => HitCopy::All,
        // Preview has separate line and location actions.
        FindCopy::Line | FindCopy::Rows => return None,
    };
    if bindings.get_command(part.binding()).is_some() {
        return crate::search_workspace_navigation_command(bindings, key, *modifiers)
            .map(Action::WorkspaceNavigation);
    }
    Some(Action::CopyHits(part, page.hit_identity(part).clone()))
}

fn preview_find_hint(bindings: &crate::keybindings::KeyBindings) -> String {
    let mut help = String::from("Find in source · F3 / Shift+F3");
    help.push_str(if bindings.get_command("alt+g").is_none() {
        "\nAlt+G · Go to match by number"
    } else {
        "\nCtrl+G · Enter @N to go to match N"
    });
    for (motion, hint) in [
        (FindMove::PreviousRow, "\nCtrl+Up · Previous matching line"),
        (FindMove::NextRow, "\nCtrl+Down · Next matching line"),
        (FindMove::First, "\nCtrl+Home · First match"),
        (FindMove::Last, "\nCtrl+End · Last match"),
    ] {
        if preview_motion_available(bindings, motion) {
            help.push_str(hint);
        }
    }
    for part in [HitCopy::Current, HitCopy::All] {
        if bindings.get_command(part.binding()).is_none() {
            help.push('\n');
            help.push_str(part.shortcut());
        }
    }
    help
}

fn preview_number_shortcut(
    bindings: &crate::keybindings::KeyBindings,
    page: &Page,
    event: &keyboard::Event,
) -> Option<Action> {
    let keyboard::Event::KeyPressed {
        key,
        modifiers,
        physical_key,
        ..
    } = event
    else {
        return None;
    };
    if !crate::find_focus::find_number_chord(key, *modifiers) {
        return None;
    }
    if bindings.get_command("alt+g").is_some() {
        return crate::search_workspace_navigation_command(bindings, key, *modifiers)
            .map(Action::WorkspaceNavigation);
    }
    Some(Action::BeginNumber(
        page.match_identity.clone(),
        *physical_key,
    ))
}

// Dispatch Enter through query_input's shortcut guard instead of on_submit:
// a held Enter can span the focus handoff from Go to line back to Find.
fn preview_enter(event: &keyboard::Event) -> bool {
    matches!(
        event,
        keyboard::Event::KeyPressed {
            modified_key: keyboard::Key::Named(keyboard::key::Named::Enter),
            ..
        }
    )
}

#[derive(Debug, Clone)]
pub(crate) enum Action {
    Confirm,
    Close,
    Reload,
    OpenDefault,
    FocusDocument,
    FocusDocumentInput,
    FocusPageNumber,
    DocumentPage(PageStep),
    TogglePageMark,
    ChoosePageMark(usize),
    EditDocumentPage(String),
    JumpDocumentPage,
    CopyPath,
    CopyText,
    CopyLine(LineSelection),
    CopyMatchingLines(Arc<()>),
    CopyHits(HitCopy, Arc<()>),
    CopyLocation(Arc<()>),
    CopySnippet(String),
    BeginNumber(Arc<()>, keyboard::key::Physical),
    EditLine(Arc<()>, String),
    Jump(Arc<()>),
    JumpToLine(usize),
    SelectLine(usize),
    ToggleWrap,
    ToggleMarkdown,
    ToggleOutline,
    ToggleFind,
    EditFind(String),
    SetMatchCase(bool),
    SetWholeWord(bool),
    SetRegex(bool),
    SetFindSelection(Option<LineSelection>),
    FindNavigate(FindMove),
    WorkspaceNavigation(crate::keybindings::Command),
    Scrolled {
        x: f32,
        y: f32,
        viewport_width: f32,
        viewport_height: f32,
    },
    SetZoom(ImageZoom),
    ZoomIn,
    ZoomOut,
    ToggleFitActual,
    ToggleCheckerboard,
}

// Resolve relative actions when handled, including two clicks delivered
// before the next redraw. The visible page can be several turns behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PageStep {
    First,
    Previous,
    Next,
    Last,
    Back,
    Forward,
    PreviousMark,
    NextMark,
}

// A repeated visit to the same page may have a different reading position.
// Only the active preview keeps this trail. It never holds decoded content.
const MAX_PAGE_VISITS: usize = 64;
const MAX_PAGE_MARKS: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
struct MarkChoice {
    ordinal: usize,
    index: usize,
}

impl std::fmt::Display for MarkChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{} · Page {}", self.ordinal, self.index + 1)
    }
}

#[derive(Clone, Copy)]
struct PageVisit {
    index: usize,
    x: f32,
    y: f32,
    layout: ReadingLayout,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadingLayout {
    Source { wrapped: bool },
    Rendered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PageDestination {
    index: usize,
    route: PageRoute,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageRoute {
    Direct,
    History(usize),
    Bookmark,
    Source(SourceJump),
}

impl PageDestination {
    fn new(index: usize) -> Self {
        Self {
            index,
            route: PageRoute::Direct,
        }
    }

    fn bookmark(index: usize) -> Self {
        Self {
            index,
            route: PageRoute::Bookmark,
        }
    }

    fn visit(self) -> Option<usize> {
        match self.route {
            PageRoute::History(visit) => Some(visit),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
struct PendingTurn {
    destination: PageDestination,
    snapshot_current: bool,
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
    close_inspector: bool,
    target: ReadTarget,
    phase: Phase,
    notice: Option<String>,
    // Keep the latest opening attempt with its original view, across page
    // turns. Dropping this page cannot deliver a late error to another file.
    pending_open: Option<codex_document::OpenRequest>,
    open_error: Option<String>,
    pending_turn: Option<PendingTurn>,
    visits: Vec<PageVisit>,
    marks: Vec<PageVisit>,
    visit: usize,
    page_input: String,
    line_input: String,
    // Reuse Go to line for @N without losing an unsubmitted line or range.
    match_draft: Option<String>,
    selection: Option<LineSelection>,
    column: Option<SelectedColumn>,
    find_open: bool,
    // Capture absolute rows once. The moving selection also follows Find hits.
    find_selection: Option<LineSelection>,
    find_query: String,
    match_case: bool,
    whole_word: bool,
    use_regex: bool,
    matches: SourceMatches,
    match_identity: Arc<()>,
    location_identity: Arc<()>,
    snapshot_current: bool,
    line_states: Vec<LineLexState>,
    markdown_blocks: Vec<MdBlock>,
    outline: Vec<OutlineItem>,
    scroll_x: f32,
    scroll_y: f32,
    viewport_width: f32,
    viewport_height: f32,
    zoom: ImageZoom,
    wrap_enabled: bool,
    markdown_rendered: bool,
    outline_open: bool,
    checkerboard: bool,
}

impl Page {
    fn new(
        session: usize,
        token: u64,
        target: ReadTarget,
        confirm: bool,
        window_height: f32,
    ) -> Self {
        Self {
            session,
            token,
            view_token: token,
            close_inspector: false,
            target,
            phase: if confirm {
                Phase::Confirm
            } else {
                Phase::Failed(None)
            },
            notice: None,
            pending_open: None,
            open_error: None,
            pending_turn: None,
            visits: Vec::new(),
            marks: Vec::new(),
            visit: 0,
            page_input: String::new(),
            line_input: String::new(),
            match_draft: None,
            selection: None,
            column: None,
            find_open: false,
            find_selection: None,
            find_query: String::new(),
            match_case: true,
            whole_word: false,
            use_regex: false,
            matches: SourceMatches::default(),
            match_identity: Arc::new(()),
            location_identity: Arc::new(()),
            snapshot_current: false,
            line_states: Vec::new(),
            markdown_blocks: Vec::new(),
            outline: Vec::new(),
            scroll_x: 0.0,
            scroll_y: 0.0,
            viewport_width: 340.0,
            viewport_height: (window_height - 240.0).max(80.0),
            zoom: ImageZoom::Fit,
            wrap_enabled: false,
            markdown_rendered: false,
            outline_open: false,
            checkerboard: true,
        }
    }

    fn default_app_path(&self) -> Option<PathBuf> {
        if self.target.remote.is_some()
            || (self.target.document_page.is_none() && self.target.codex_scope.is_none())
        {
            return None;
        }
        match &self.phase {
            Phase::Ready(preview) => Some(preview.path.clone()),
            Phase::Failed(Some(_)) if self.target.fallback.is_none() => {
                Some(self.target.base.join(&self.target.relative))
            }
            _ => None,
        }
    }

    fn navigation(&self) -> Option<(usize, usize)> {
        match &self.phase {
            Phase::Ready(Preview {
                document: Some(doc),
                ..
            }) if doc.pages > 1 => Some((
                self.pending_turn
                    .map_or(doc.index, |turn| turn.destination.index),
                doc.pages,
            )),
            _ => None,
        }
    }

    fn current_page_number(&self) -> Option<usize> {
        self.navigation().map(|(index, _)| index + 1)
    }

    fn action_token(&self, action: &Action) -> u64 {
        // A batch of navigation gestures belongs to one view even if its
        // first click starts a read. Snapshot actions must still expire.
        match action {
            Action::DocumentPage(_)
            | Action::FocusDocumentInput
            | Action::FocusPageNumber
            | Action::EditDocumentPage(_)
            | Action::JumpDocumentPage => self.view_token,
            _ => self.token,
        }
    }

    fn can_turn_to(&self, index: usize) -> bool {
        self.navigation()
            .is_some_and(|(current, pages)| index < pages && index != current)
    }

    fn reading_layout(&self) -> ReadingLayout {
        if self.markdown_rendered {
            ReadingLayout::Rendered
        } else {
            ReadingLayout::Source {
                wrapped: self.wrap_enabled,
            }
        }
    }

    fn set_rendered(&mut self, rendered: bool) {
        if self.markdown_rendered != rendered {
            self.markdown_rendered = rendered;
            self.scroll_x = 0.;
            self.scroll_y = 0.;
        }
    }

    fn position(&self, index: usize) -> PageVisit {
        PageVisit {
            index,
            x: self.scroll_x,
            y: self.scroll_y,
            layout: self.reading_layout(),
        }
    }

    fn mark(&self, index: usize) -> Option<PageVisit> {
        self.marks.iter().find(|m| m.index == index).copied()
    }

    // Keep the numbered list in page order and separate from the visit
    // trail. A mark stays where it was set, even after another visit.
    fn toggle_mark(&mut self) -> Result<(), &'static str> {
        let Some((index, _)) = self.navigation().filter(|_| self.snapshot_current) else {
            return Ok(());
        };
        match self.marks.binary_search_by_key(&index, |mark| mark.index) {
            Ok(i) => {
                self.marks.remove(i);
            }
            Err(_) if self.marks.len() >= MAX_PAGE_MARKS => {
                return Err("All 64 bookmarks are in use. Remove one before adding another.");
            }
            Err(i) => self.marks.insert(i, self.position(index)),
        }
        // Never reinterpret a half-entered ordinal after a list edit.
        if self.page_input.trim_start().starts_with('#') {
            self.page_input.clear();
        }
        Ok(())
    }

    fn restore_position(&mut self, saved: PageVisit) {
        if saved.layout == self.reading_layout() {
            self.scroll_x = saved.x;
            self.scroll_y = saved.y;
        } else {
            self.scroll_x = 0.;
            self.scroll_y = 0.;
        }
    }

    fn restore_bookmark(&mut self, destination: PageDestination) -> bool {
        if destination.route != PageRoute::Bookmark {
            return false;
        }
        let Some(saved) = self.mark(destination.index) else {
            return false;
        };
        self.restore_position(saved);
        true
    }

    fn step_target(&self, step: PageStep) -> Option<PageDestination> {
        let (current, pages) = self.navigation()?;
        let index = match step {
            PageStep::First => 0,
            PageStep::Previous => current.checked_sub(1)?,
            PageStep::Next => current + 1,
            PageStep::Last => pages - 1,
            PageStep::PreviousMark | PageStep::NextMark => {
                let target = if step == PageStep::PreviousMark {
                    self.marks
                        .iter()
                        .rev()
                        .find(|m| m.index < current)
                        .or_else(|| self.marks.last())
                } else {
                    self.marks
                        .iter()
                        .find(|m| m.index > current)
                        .or_else(|| self.marks.first())
                }?;
                return (target.index != current).then(|| PageDestination::bookmark(target.index));
            }
            PageStep::Back | PageStep::Forward => {
                let back = matches!(step, PageStep::Back);
                let visit = match self.pending_turn.map(|turn| turn.destination) {
                    // A new page still decoding is a provisional end of
                    // the trail. Back cancels it without losing our place.
                    Some(dest)
                        if dest.visit().is_none()
                            && Some(dest.index) != self.target.document_page =>
                    {
                        back.then_some(self.visit)?
                    }
                    pending => {
                        let cursor = pending
                            .and_then(PageDestination::visit)
                            .unwrap_or(self.visit);
                        if back {
                            cursor.checked_sub(1)?
                        } else {
                            cursor + 1
                        }
                    }
                };
                return Some(PageDestination {
                    index: self.visits.get(visit)?.index,
                    route: PageRoute::History(visit),
                });
            }
        };
        self.can_turn_to(index).then(|| PageDestination::new(index))
    }

    // A second address on the page being decoded replaces the first.
    // Entering just its number explicitly cancels a pending line or mark.
    fn replaces_pending_position(&self, route: PageRoute) -> bool {
        self.pending_turn.is_some_and(|turn| match route {
            PageRoute::Bookmark | PageRoute::Source(_) => true,
            PageRoute::Direct => matches!(
                turn.destination.route,
                PageRoute::Bookmark | PageRoute::Source(_)
            ),
            PageRoute::History(_) => false,
        })
    }

    // Only the reader holding this view's token may start a follow-up read.
    // Keep a single destination, including when turning back to the visible page.
    fn request_page(&mut self, destination: PageDestination) -> Option<PageDestination> {
        let (current, pages) = self.navigation()?;
        if destination.index >= pages
            || (destination.index == current && !self.replaces_pending_position(destination.route))
        {
            return None;
        }
        self.page_input.clear();
        if let Some(turn) = &mut self.pending_turn {
            turn.destination = destination;
            None
        } else {
            Some(destination)
        }
    }

    fn begin_read(&mut self, requested: Option<PageDestination>) {
        self.pending_turn = self.navigation().map(|(current, _)| PendingTurn {
            destination: requested.unwrap_or_else(|| PageDestination::new(current)),
            snapshot_current: self.snapshot_current,
        });
        self.snapshot_current = false;
    }

    fn take_queued_page(&mut self, result: &Result<Preview, String>) -> Option<PageDestination> {
        let turn = self.pending_turn?;
        let (_, pages) = self.navigation()?;
        let doc = result.as_ref().ok().and_then(|p| p.document.as_ref());
        // The history cursor moves only in finish_read, after the final
        // successful decode. Never replay an old destination after a resize.
        let Some(doc) = doc.filter(|doc| doc.pages == pages) else {
            self.page_input.clear();
            self.pending_turn = None;
            return None;
        };
        if doc.index == turn.destination.index {
            return None;
        }
        self.pending_turn = None;
        self.snapshot_current = turn.snapshot_current;
        Some(turn.destination)
    }

    // A new visit drops the forward branch only after the read succeeds.
    // Return whether the new view needs a fresh selection and scroll position.
    fn record_visit(&mut self, doc: &DocumentPage, turn: Option<PendingTurn>) -> bool {
        let same_count = matches!(&self.phase, Phase::Ready(previous)
            if previous.document.as_ref().is_some_and(|old| old.pages == doc.pages));
        if !same_count || doc.pages <= 1 {
            self.visits.clear();
            self.marks.clear();
            self.visit = 0;
        }
        let restore = turn.and_then(|turn| turn.destination.visit()).filter(|&v| {
            self.visits
                .get(v)
                .is_some_and(|saved| saved.index == doc.index)
        });
        let moved = self.target.document_page != Some(doc.index)
            || restore.is_some_and(|v| v != self.visit);
        // Appending to a file may increase the page count without moving
        // the reader. Preserve its viewport even when rebuilding the trail.
        if moved {
            let layout = self.reading_layout();
            if let Some(current) = self.visits.get_mut(self.visit) {
                current.x = self.scroll_x;
                current.y = self.scroll_y;
                current.layout = layout;
            }
            self.scroll_x = 0.;
            self.scroll_y = 0.;
        }
        if let Some(visit) = restore.filter(|_| moved) {
            self.visit = visit;
            self.restore_position(self.visits[visit]);
        } else if doc.pages > 1 {
            if let Some(turn) = turn.filter(|t| t.destination.index == doc.index) {
                self.restore_bookmark(turn.destination);
            }
            if !moved && !self.visits.is_empty() {
                return false;
            }
            self.visits.truncate(self.visit + 1);
            if self.visits.len() == MAX_PAGE_VISITS {
                self.visits.remove(0);
            }
            self.visit = self.visits.len();
            self.visits.push(self.position(doc.index));
        }
        moved
    }

    fn page_number(&self) -> Result<Option<PageDestination>, String> {
        let Some((current, pages)) = self.navigation() else {
            return Ok(None);
        };
        if self.page_input.is_empty() {
            return Ok(None);
        }
        let input = self.page_input.trim();
        let (address, line) = match input.split_once(':') {
            Some((page, line)) => (page, Some(line)),
            None => (input, None),
        };
        let destination = if let Some(ordinal) = address.strip_prefix('#') {
            let mark = positive_number(ordinal)
                .and_then(|n| self.marks.get(n - 1))
                .ok_or_else(|| match self.marks.len() {
                    0 => "No bookmarks yet. Use Mark to save this page.".into(),
                    1 => "Only bookmark #1 is available.".into(),
                    n => format!("Choose a bookmark from #1 to #{n}."),
                })?;
            PageDestination::bookmark(mark.index)
        } else {
            let target = page_jump_target(address, current + 1, pages)
                .ok_or_else(|| format!("Pages 1–{pages}. Try .+2, .-2, 50% or $."))?;
            PageDestination::new(target - 1)
        };
        if let Some(line) = line {
            // A bookmark supplies the page. Explicit lines take precedence
            // over its saved scroll offset and never change the bookmark.
            let jump = SourceJump::parse(line, None, usize::MAX)
                .map_err(|_| "Use page:line, page:line:column or page:first-last.")?;
            return Ok(Some(PageDestination {
                index: destination.index,
                route: PageRoute::Source(jump),
            }));
        }
        Ok((destination.index != current
            || destination.route == PageRoute::Bookmark
            || self.replaces_pending_position(destination.route))
        .then_some(destination))
    }

    // A focused editor may otherwise insert a printable Alt chord before
    // the application's workspace navigation handler gets the event.
    fn document_input_shortcut(
        &self,
        bindings: &crate::keybindings::KeyBindings,
        event: &keyboard::Event,
    ) -> Option<Action> {
        self.document_shortcut(bindings, event).or_else(|| {
            self.navigation()?;
            let keyboard::Event::KeyPressed {
                key,
                modifiers,
                repeat: false,
                ..
            } = event
            else {
                return None;
            };
            if !modifiers.alt() {
                return None;
            }
            crate::search_workspace_navigation_command(bindings, key, *modifiers)
                .map(Action::WorkspaceNavigation)
        })
    }

    fn document_shortcut(
        &self,
        bindings: &crate::keybindings::KeyBindings,
        event: &keyboard::Event,
    ) -> Option<Action> {
        use keyboard::{key::Named, Key, Modifiers};
        let keyboard::Event::KeyPressed {
            key,
            modifiers,
            repeat,
            ..
        } = event
        else {
            return None;
        };
        if *modifiers == Modifiers::CTRL {
            return match key {
                Key::Character(ch)
                    if ch.eq_ignore_ascii_case("j")
                        && bindings.get_command("ctrl+j").is_none()
                        && self.current_page_number().is_some() =>
                {
                    Some(Action::FocusPageNumber)
                }
                Key::Character(ch)
                    if ch.eq_ignore_ascii_case("o")
                        && bindings.get_command("ctrl+o").is_none()
                        && self.default_app_path().is_some() =>
                {
                    Some(Action::OpenDefault)
                }
                Key::Character(ch)
                    if ch.eq_ignore_ascii_case("r")
                        && bindings.get_command("ctrl+r").is_none()
                        && matches!(self.phase, Phase::Ready(_) | Phase::Failed(_)) =>
                {
                    Some(Action::Reload)
                }
                _ => None,
            };
        }
        self.navigation()?;
        if *modifiers == (Modifiers::CTRL | Modifiers::ALT)
            && crate::find_focus::is_copy_key(key)
            && !repeat
            && bindings.get_command("ctrl+alt+y").is_none()
        {
            return Some(Action::CopyLocation(self.location_identity.clone()));
        }
        if *modifiers == Modifiers::ALT
            && matches!(key, Key::Character(ch) if ch.eq_ignore_ascii_case("m"))
            && !repeat
            && bindings.get_command("alt+m").is_none()
        {
            return Some(Action::TogglePageMark);
        }
        let (binding, step) = match (*modifiers, key) {
            (mods, Key::Named(Named::PageUp)) if mods == (Modifiers::ALT | Modifiers::SHIFT) => {
                ("shift+alt+pageup", PageStep::PreviousMark)
            }
            (mods, Key::Named(Named::PageDown)) if mods == (Modifiers::ALT | Modifiers::SHIFT) => {
                ("shift+alt+pagedown", PageStep::NextMark)
            }
            (Modifiers::ALT, Key::Named(Named::ArrowLeft)) => ("alt+left", PageStep::Back),
            (Modifiers::ALT, Key::Named(Named::ArrowRight)) => ("alt+right", PageStep::Forward),
            (Modifiers::ALT, Key::Named(Named::Home)) => ("alt+home", PageStep::First),
            (Modifiers::ALT, Key::Named(Named::End)) => ("alt+end", PageStep::Last),
            (Modifiers::ALT, Key::Named(Named::PageUp)) => ("alt+pageup", PageStep::Previous),
            (Modifiers::ALT, Key::Named(Named::PageDown)) => ("alt+pagedown", PageStep::Next),
            (Modifiers::NONE, Key::Named(Named::PageUp)) => ("pageup", PageStep::Previous),
            (Modifiers::NONE, Key::Named(Named::PageDown)) => ("pagedown", PageStep::Next),
            _ => return None,
        };
        bindings
            .get_command(binding)
            .is_none()
            .then_some(Action::DocumentPage(step))
    }

    fn selected_text(&self) -> Option<&str> {
        let Phase::Ready(Preview {
            content: Content::Text(text),
            lines,
            ..
        }) = &self.phase
        else {
            return None;
        };
        self.selection?.text(text, lines)
    }

    fn location_target(&self) -> Option<LocationTarget<'_>> {
        let Phase::Ready(preview) = &self.phase else {
            return None;
        };
        if !self.snapshot_current || self.pending_turn.is_some() {
            return None;
        }
        // The page field can contain a draft or a queued destination. Export
        // only the committed page, with no hidden selection in rendered mode.
        let document = preview.document.as_ref().filter(|doc| doc.pages > 1);
        if let Some(doc) = document {
            if self.selection.is_none() || self.markdown_rendered {
                return Some(LocationTarget::Document(doc.index + 1, None));
            }
        }
        let selection = self.selection?;
        let text = self.selected_text()?;
        if self.column.is_some() {
            self.column_range(selection.first(), text)?;
        }
        if let Some(doc) = document {
            return Some(LocationTarget::Document(doc.index + 1, Some(selection)));
        }
        // A single extracted page has neither a page field nor source rows.
        if preview.extracted() || self.markdown_rendered || !preview.path.is_absolute() {
            return None;
        }
        let path = preview.path.to_str()?;
        if crate::review_text::line_is_unsafe(path) {
            return None;
        }
        Some(LocationTarget::File(path, selection))
    }

    fn location_text(&self, identity: &Arc<()>) -> Option<String> {
        if !Arc::ptr_eq(identity, &self.location_identity) {
            return None;
        }
        let number;
        let (prefix, selection) = match self.location_target()? {
            LocationTarget::Document(page, None) => return Some(page.to_string()),
            LocationTarget::Document(page, Some(lines)) => {
                if lines.multiple() {
                    return Some(format!("{page}:{}-{}", lines.first(), lines.last()));
                }
                number = page.to_string();
                (number.as_str(), lines)
            }
            LocationTarget::File(path, lines) => {
                if lines.multiple() {
                    return Some(format!("{path}#L{}-L{}", lines.first(), lines.last()));
                }
                (path, lines)
            }
        };
        let row = selection.first();
        let column = match self.column {
            Some(SelectedColumn::Entered(n) | SelectedColumn::Reported(n)) => Some(n),
            None => match self
                .matches
                .active()
                .filter(|hit| self.find_open && hit.line == row)
            {
                // Regex and literal hits are byte offsets. Count Unicode scalars
                // only when copying, never on a normal preview redraw.
                Some(hit) => Some(self.selected_text()?.get(..hit.start)?.chars().count() + 1),
                None => None,
            },
        };
        Some(match column {
            Some(column) => format!("{prefix}:{row}:{column}"),
            None => format!("{prefix}:{row}"),
        })
    }

    fn reset_find_identity(&mut self) {
        // An ordinal from another query, scope or reload can mean a different hit.
        self.cancel_number();
        self.match_identity = Arc::new(());
        self.location_identity = Arc::new(());
    }

    fn set_find_open(&mut self, open: bool) {
        if self.find_open != open {
            self.find_open = open;
            if !open && self.find_selection.take().is_some() {
                self.update_matches();
            } else {
                self.reset_find_identity();
            }
        }
    }

    fn set_find_selection(&mut self, target: Option<LineSelection>) {
        if !self.find_open || self.markdown_rendered || self.find_selection == target {
            return;
        }
        if let Some(range) = target {
            // An earlier click cannot lock a different selection after navigation.
            if self.find_selection.is_some()
                || self.selection != Some(range)
                || self.selected_text().is_none()
            {
                return;
            }
        }
        self.find_selection = target;
        self.update_matches();
    }

    fn copyable_line_count(&self) -> Result<usize, &'static str> {
        if !self.snapshot_current {
            return Err("Reload the file before copying matching lines.");
        }
        self.matches.copyable_line_count()
    }

    fn hit_identity(&self, part: HitCopy) -> &Arc<()> {
        // Only the current hit changes when navigating within the same query.
        match part {
            HitCopy::Current => &self.location_identity,
            HitCopy::All => &self.match_identity,
        }
    }

    fn hit_text(&self, part: HitCopy, identity: &Arc<()>) -> Option<String> {
        if !self.find_open
            || self.markdown_rendered
            || !self.snapshot_current
            || !Arc::ptr_eq(identity, self.hit_identity(part))
        {
            return None;
        }
        let Phase::Ready(Preview {
            content: Content::Text(source),
            lines,
            ..
        }) = &self.phase
        else {
            return None;
        };
        let active;
        let hits = match part {
            HitCopy::Current => {
                active = self.matches.active()?;
                std::slice::from_ref(&active)
            }
            HitCopy::All => self.matches.copyable_hits().ok()?,
        };
        // Source ranges are disjoint. Even with one LF per boundary this
        // stays within the 64 KiB preview plus at most 4,095 separators.
        let mut copied = String::new();
        for (index, hit) in hits.iter().enumerate() {
            let line = hit.line.checked_sub(1)?;
            lines.get(line)?;
            let text = source_line(source, lines, line).get(hit.start..hit.end)?;
            if text.is_empty() || crate::review_text::message_is_unsafe(text) {
                return None;
            }
            if index != 0 {
                copied.push('\n');
            }
            copied.push_str(text);
        }
        Some(copied)
    }

    fn matching_text(&self, identity: &Arc<()>) -> Option<String> {
        if !self.find_open || self.markdown_rendered || !Arc::ptr_eq(identity, &self.match_identity)
        {
            return None;
        }
        let count = self.copyable_line_count().ok()?;
        let Phase::Ready(Preview {
            content: Content::Text(text),
            lines,
            ..
        }) = &self.phase
        else {
            return None;
        };
        // Keep each included line's own separator, even across skipped rows.
        // As with Copy line, omit only the final included line's terminator.
        let mut copied = String::new();
        for (i, line) in self.matches.matching_lines().enumerate() {
            let start = *lines.get(line - 1)?;
            let end = if i + 1 == count {
                start + source_line(text, lines, line - 1).len()
            } else {
                *lines.get(line)?
            };
            copied.push_str(text.get(start..end)?);
        }
        Some(copied)
    }

    fn edit_find(&mut self, query: &str) {
        // Keep one extra character to distinguish a rejected paste from
        // a valid expression of exactly QUERY_LIMIT characters. Never run a
        // clipped expression, including after a mode change or file reload.
        self.find_query.clear();
        for (index, ch) in query.chars().enumerate() {
            if index == QUERY_LIMIT {
                self.find_query.push('…');
                break;
            }
            self.find_query.push(
                if ch.is_control() || jterm_core::review_input::is_visual_spoofing_character(ch) {
                    '\u{fffd}'
                } else {
                    ch
                },
            );
        }
        self.update_matches();
    }

    fn update_matches(&mut self) {
        self.reset_find_identity();
        self.matches.clear_active();
        self.index_source();
    }

    fn index_source(&mut self) {
        let Phase::Ready(Preview {
            content: Content::Text(text),
            lines,
            ..
        }) = &self.phase
        else {
            return;
        };
        let (source, first) = if let Some(range) = self.find_selection {
            // Never widen the scope or reuse earlier hits if a reload removes
            // an endpoint. Unchecking the range remains possible.
            let Some(slice) = range.text(text, lines) else {
                self.matches = SourceMatches::missing_range();
                return;
            };
            (slice, range.first())
        } else {
            (text.as_str(), 1)
        };
        self.matches.index_from(
            source,
            first,
            &self.find_query,
            self.match_case,
            self.whole_word,
            self.use_regex,
        );
    }

    fn column_range(&self, row: usize, line: &str) -> Option<Range<usize>> {
        self.selection
            .filter(|selection| selection.first() == row)?;
        let (SelectedColumn::Reported(column) | SelectedColumn::Entered(column)) = self.column?;
        source_column(line, column)
    }

    fn navigate_find(&mut self, movement: FindMove) -> bool {
        let anchor = self
            .selection
            .filter(|_| matches!(movement, FindMove::Next | FindMove::Previous))
            .map(|selection| {
                let row = selection.first();
                let byte = self
                    .selected_text()
                    .and_then(|line| self.column_range(row, line))
                    .map(|range| range.start);
                (row, byte)
            });
        let Some(hit) = self.matches.navigate(movement, anchor) else {
            return false;
        };
        self.select_line(hit.line);
        true
    }

    fn reveal_text(&self) -> Option<(String, &str)> {
        let row = self.selection?.first();
        let line = self.selected_text()?;
        let Phase::Ready(preview) = &self.phase else {
            return None;
        };
        let start = self
            .matches
            .active()
            .filter(|hit| self.find_open && hit.line == row)
            .map(|hit| hit.start)
            .or_else(|| self.column_range(row, line).map(|column| column.start))?;
        let digits = preview.lines.len().to_string().len().max(2);
        let (prefix, suffix) = line.split_at_checked(start)?;
        Some((format!("{row:>digits$} │ {prefix}"), suffix))
    }

    fn jump_input(&self) -> &str {
        self.match_draft.as_deref().unwrap_or(&self.line_input)
    }

    fn edit_jump_input(&mut self, value: &str) {
        let value = line_jump_input(value);
        if value.trim_start().starts_with('@') {
            self.match_draft = Some(value);
        } else {
            self.match_draft = None;
            self.line_input = value;
        }
    }

    fn cancel_number(&mut self) -> bool {
        if self.match_draft.take().is_none() {
            return false;
        }
        if self.snapshot_current {
            self.notice = None;
        }
        true
    }

    fn jump_to_input(&mut self) -> Result<(), String> {
        let Phase::Ready(
            preview @ Preview {
                content: Content::Text(_),
                ..
            },
        ) = &self.phase
        else {
            return Err("No source lines to jump to.".into());
        };
        let count = preview.lines.len();
        let input = self.jump_input().trim();
        if let Some(number) = input.strip_prefix('@') {
            if !self.find_open || self.markdown_rendered || self.matches.is_empty() {
                return Err("Find matches first, then enter @N to select match N.".into());
            }
            if !self.snapshot_current {
                return Err("Reload the file before jumping by match number.".into());
            }
            let hit = positive_number(number)
                .and_then(|number| self.matches.select_number(number))
                .ok_or_else(|| {
                    format!(
                        "Enter a match number from @1 to @{}.",
                        self.matches.hits(None).len()
                    )
                })?;
            self.select_line(hit.line);
            return Ok(());
        }
        let anchor = self
            .selection
            .filter(|s| s.fits(count))
            .map(LineSelection::first);
        let jump = SourceJump::parse(input, anchor, count)?;
        let selection = jump.validate(preview)?;
        self.apply_source_jump(jump, selection);
        Ok(())
    }

    fn apply_source_jump(&mut self, jump: SourceJump, selection: LineSelection) {
        self.set_rendered(false);
        self.select_lines(selection);
        if let SourceJump::Column { row, column } = jump {
            self.column = Some(SelectedColumn::Entered(column));
            self.line_input = format!("{row}:{column}");
        }
        self.matches.clear_active();
    }

    fn jump_on_visible_page(&mut self, jump: SourceJump) -> bool {
        let Phase::Ready(preview) = &self.phase else {
            return false;
        };
        match jump.validate(preview) {
            Ok(selection) => {
                self.apply_source_jump(jump, selection);
                true
            }
            Err(error) => {
                self.notice = Some(error);
                false
            }
        }
    }

    fn select_line(&mut self, line: usize) {
        self.select_lines(LineSelection::single(line));
    }

    fn click_line(&mut self, line: usize, extend: bool) {
        let Phase::Ready(Preview {
            content: Content::Text(text),
            lines,
            ..
        }) = &self.phase
        else {
            return;
        };
        if text.is_empty() || !(1..=lines.len()).contains(&line) {
            return;
        }
        // A reload may have removed either endpoint. Never extend a
        // partially invalid selection into a new, apparently valid range.
        let anchor = self
            .selection
            .filter(|existing| extend && existing.fits(lines.len()))
            .map_or(line, |existing| existing.anchor);
        self.select_lines(LineSelection {
            anchor,
            extent: line,
        });
        self.matches.clear_active();
    }

    fn select_lines(&mut self, selection: LineSelection) {
        // A Find step can move the column without changing the selected line.
        self.match_draft = None;
        self.location_identity = Arc::new(());
        self.selection = Some(selection);
        self.column = None;
        self.line_input = if selection.multiple() {
            format!("{}-{}", selection.first(), selection.last())
        } else {
            selection.first().to_string()
        };
        self.notice = None;
    }

    /// Publish a new snapshot after the worker finishes. A failed reload leaves
    /// the existing content, scroll position and search results usable.
    fn finish_read(&mut self, result: Result<Preview, String>) -> bool {
        // A failed reload can leave the previous snapshot visible for
        // navigation. Bulk copy only uses a successfully refreshed snapshot.
        let turn = self.pending_turn.take();
        // Validate before replacing the snapshot, clearing Find, or
        // truncating the forward history. A shortened document may have
        // returned page one instead of the requested page.
        let requested = turn.and_then(|turn| {
            let PageRoute::Source(jump) = turn.destination.route else {
                return None;
            };
            let preview = result.as_ref().ok()?;
            let doc = preview.document.as_ref()?;
            (doc.index == turn.destination.index && doc.pages == self.navigation()?.1)
                .then_some((turn, preview, jump))
        });
        let position = if let Some((turn, preview, jump)) = requested {
            match jump.validate(preview) {
                Ok(selection) => Some((jump, selection)),
                Err(error) => {
                    self.snapshot_current = turn.snapshot_current;
                    self.notice = Some(format!("Page {}. {error}", turn.destination.index + 1));
                    return false;
                }
            }
        } else {
            None
        };
        self.snapshot_current = result.is_ok();
        self.reset_find_identity();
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
        if let Some(document) = &preview.document {
            if !matches!(self.phase, Phase::Ready(_))
                && preview
                    .path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| {
                        matches!(
                            ext.to_ascii_lowercase().as_str(),
                            "docx" | "pptx" | "odt" | "odp" | "epub"
                        )
                    })
            {
                self.wrap_enabled = true;
            }
            // Commit navigation only after loading the requested page. Retry
            // and reload keep the last successful page on a decoding error.
            // A reload can replace a comic's text index with an image at the
            // same page number. No text coordinates survive that change.
            if self.record_visit(document, turn) || matches!(preview.content, Content::Image { .. })
            {
                self.selection = None;
                self.column = None;
                self.line_input.clear();
                self.find_selection = None;
                self.matches.clear_active();
            }
            self.target.document_page = Some(document.index);
        } else {
            self.visits.clear();
            self.marks.clear();
            self.visit = 0;
        }
        if let Ok(relative) = preview.path.strip_prefix(&self.target.base) {
            self.target.relative = relative.to_path_buf();
            self.target.fallback = None;
        }
        if let Some((line, column)) = preview.location {
            // The original link sets the first reading position. Later
            // reloads keep the user's selection, just like plain paths.
            self.target.location = None;
            self.select_line(line);
            self.column = column.map(SelectedColumn::Reported);
        }
        match &preview.content {
            Content::Text(text) => {
                let lang = preview.language();
                self.line_states = if text.len() <= 300_000 {
                    let lines =
                        (0..preview.lines.len()).map(|idx| source_line(text, &preview.lines, idx));
                    precompute_line_states(lines, lang)
                } else {
                    Vec::new()
                };
                self.markdown_blocks = if lang.is_markdown() {
                    parse_markdown_blocks(text)
                } else {
                    Vec::new()
                };
                self.outline = extract_outline(text, lang);
                if self.outline.is_empty() {
                    self.outline_open = false;
                }
            }
            Content::Image { .. } => {
                // An invisible Find bar must not consume Escape after leaving
                // a comic's text index. Preserve the query for the next index.
                self.find_open = false;
                self.matches = SourceMatches::default();
                self.find_selection = None;
                self.line_states.clear();
                self.markdown_blocks.clear();
                self.outline.clear();
                self.outline_open = false;
            }
        }
        if let Some((jump, selection)) = position {
            self.apply_source_jump(jump, selection);
        }
        let reveal = preview.location.is_some() || position.is_some();
        self.phase = Phase::Ready(preview);
        self.index_source();
        reveal
    }
}

struct KeyboardOwner {
    window: iced::window::Id,
    attachment: Attachment,
    view_token: u64,
    suspended: bool,
}

impl KeyboardOwner {
    fn capture(
        window: Option<iced::window::Id>,
        session: Option<&crate::Session>,
        view_token: u64,
    ) -> Option<Self> {
        Some(Self {
            window: window?,
            attachment: session?.view_attachment.input_ticket()?,
            view_token,
            suspended: false,
        })
    }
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
    pub(crate) fn opening_file(&self) -> bool {
        self.page
            .as_ref()
            .is_some_and(|page| page.pending_open.is_some())
    }

    pub(crate) fn poll_default_app(&mut self) -> bool {
        let Some(page) = &mut self.page else {
            return false;
        };
        let Some(result) = page
            .pending_open
            .as_ref()
            .and_then(|request| request.poll())
        else {
            return false;
        };
        page.pending_open = None;
        page.open_error = result.err();
        true
    }

    pub(crate) fn owns_keyboard(&self) -> bool {
        self.keyboard_owner
            .as_ref()
            .is_some_and(|owner| !owner.suspended)
    }

    fn sync_keyboard_focus(&mut self, current: bool, focused: bool) {
        // Opening the default app temporarily blurs Frost. Keep the original
        // document's ticket so Escape returns to Codex after switching back.
        // Losing the pane, attachment or view still retires it immediately.
        let document = self
            .page
            .as_ref()
            .is_some_and(|page| page.target.document_page.is_some());
        if !current || (!focused && !document) {
            self.release_keyboard();
            return;
        }
        if let Some(owner) = &mut self.keyboard_owner {
            owner.suspended = !focused;
        }
        if !focused {
            if let Some(held) = &mut self.held_escape {
                held.dismiss_on_release = false;
            }
        }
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
        let page = self.page.as_mut()?;
        let owner = (page.session, page.token);
        if !accepts_request(Some(owner), (session, token), active) {
            if owner == (session, token) {
                page.pending_turn = None;
            }
            return None;
        }
        Some(page)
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

fn preview_scrolled(token: u64) -> impl Fn(scrollable::Viewport) -> Message {
    move |viewport| {
        Message::FilePreviewAction(
            token,
            Action::Scrolled {
                x: viewport.absolute_offset().x,
                y: viewport.absolute_offset().y,
                viewport_width: viewport.bounds().width,
                viewport_height: viewport.bounds().height,
            },
        )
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

fn page_input_id(token: u64) -> iced::widget::Id {
    iced::widget::Id::from(format!("local-preview-page-{token}"))
}

fn line_input_id(token: u64) -> iced::widget::Id {
    iced::widget::Id::from(format!("local-file-preview-line-{token}"))
}

fn vertical_only() -> scrollable::Direction {
    scrollable::Direction::Vertical(scrollable::Scrollbar::default())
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
        let current = self.owner_window == Some(owner.window)
            && self.terminal_input_unblocked()
            && !self.overlay_owns_escape()
            && self.reference_inspector_visible()
            && self.reference_inspector_tab == InspectorTab::Files
            && self.file_preview.page.as_ref().is_some_and(|page| {
                page.view_token == owner.view_token
                    && page
                        .target
                        .is_current(&self.sidebar, self.codex_ide.as_ref())
                    && self.sessions.get(self.active).is_some_and(|session| {
                        session.id == page.session
                            && !session.transcript_read_only()
                            && session.view_attachment.matches(&owner.attachment)
                    })
            });
        self.file_preview.sync_keyboard_focus(current, self.focused);
    }

    pub(crate) fn route_file_preview_escape(
        &mut self,
        event: &keyboard::Event,
    ) -> Option<Task<Message>> {
        let composing =
            self.file_preview.owns_keyboard() && self.native_enter_ownership.lock().ime_composing();
        match self.file_preview.route_escape(event, composing) {
            EscapeAction::Pass => {}
            EscapeAction::Consume => return Some(Task::none()),
            EscapeAction::Close => {
                if let Some(page) = self
                    .file_preview
                    .page
                    .as_mut()
                    .filter(|page| page.find_open)
                {
                    if page.cancel_number() {
                        return Some(crate::find_focus::refocus(find_input_id(page.view_token)));
                    }
                    page.set_find_open(false);
                    return Some(Task::none());
                }
                return Some(self.close_file_preview_from_input());
            }
        }
        if !self.file_preview.owns_keyboard() || composing {
            return None;
        }
        let keyboard::Event::KeyPressed {
            key,
            modifiers,
            repeat: false,
            ..
        } = event
        else {
            return None;
        };
        let (token, view_token, has_text, has_image, find_open) = {
            let page = self.file_preview.page.as_ref()?;
            if let Some(action) = page.document_shortcut(&self.keybindings, event) {
                return Some(self.update_file_preview(page.action_token(&action), action));
            }
            let (has_text, has_image) = match &page.phase {
                Phase::Ready(Preview {
                    content: Content::Text(t),
                    ..
                }) => (!t.is_empty(), false),
                Phase::Ready(Preview {
                    content: Content::Image { .. },
                    ..
                }) => (false, true),
                _ => (false, false),
            };
            (
                page.token,
                page.view_token,
                has_text,
                has_image,
                page.find_open,
            )
        };
        let ctrl = (modifiers.control() || modifiers.command()) && !modifiers.alt();
        if ctrl && !modifiers.shift() {
            if let keyboard::Key::Character(ch) = key {
                match ch.to_ascii_lowercase().as_str() {
                    "f" if has_text => {
                        if let Some(page) = self.file_preview.page.as_mut() {
                            page.cancel_number();
                            page.set_rendered(false);
                            page.set_find_open(true);
                        }
                        return Some(iced::widget::operation::focus(find_input_id(view_token)));
                    }
                    "g" if has_text => {
                        if let Some(page) = self.file_preview.page.as_mut() {
                            page.set_rendered(false);
                        }
                        let input = line_input_id(view_token);
                        return Some(
                            iced::widget::operation::focus(input.clone())
                                .chain(iced::widget::operation::select_all(input)),
                        );
                    }
                    _ => {}
                }
            }
        }
        if !ctrl && !modifiers.alt() {
            if matches!(key, keyboard::Key::Named(keyboard::key::Named::F3)) && find_open {
                return Some(self.update_file_preview(
                    token,
                    Action::FindNavigate(FindMove::step(modifiers.shift())),
                ));
            }
            if has_image {
                if let keyboard::Key::Character(ch) = key {
                    match ch.as_str() {
                        "+" | "=" => return Some(self.update_file_preview(token, Action::ZoomIn)),
                        "-" => return Some(self.update_file_preview(token, Action::ZoomOut)),
                        "0" => {
                            return Some(
                                self.update_file_preview(token, Action::SetZoom(ImageZoom::Fit)),
                            )
                        }
                        _ => {}
                    }
                }
            }
        }
        None
    }

    fn close_file_preview_from_input(&mut self) -> Task<Message> {
        let return_focus = self.file_preview.owns_keyboard();
        let close_inspector = self
            .file_preview
            .page
            .as_ref()
            .is_some_and(|p| p.close_inspector);
        self.file_preview.close();
        if close_inspector {
            self.reference_inspector_open = false;
            self.reference_inspector_drawer = false;
            self.sync_reference_inspector_geometry();
        }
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
        let target = ReadTarget::reference(path, Path::new(&cwd), location).map(|mut target| {
            // Inline CLI links still require the same local confirmation
            // and cwd check as terminal output. Keep literal :line handling.
            if target.location.is_none()
                && target.fallback.is_none()
                && session.terminal.inline_text_scope().is_some()
                && crate::codex_preview::foreground_codex(session.child_pid).is_some()
            {
                target.document_page = Some(0);
            }
            target
        });
        self.present_file_preview(session_id, target, true)
    }

    // The caller has verified the foreground Codex job, gesture and
    // attachment. Opening the Files inspector can now resize the PTY.
    pub(crate) fn preview_codex_document(
        &mut self,
        session_id: usize,
        path: &Path,
    ) -> Task<Message> {
        if !self.sessions.get(self.active).is_some_and(|session| {
            session.id == session_id
                && !session.managed_remote
                && !session.transcript_read_only()
                && session.observed_ssh_command().is_none()
        }) {
            return Task::none();
        }
        self.present_file_preview(session_id, ReadTarget::codex_document(path), false)
    }

    pub(crate) fn preview_codex_path(&mut self, root: &Path, path: &str) -> Task<Message> {
        let Some(session) = self.sessions.get(self.active) else {
            return Task::none();
        };
        let Some(scope) = self
            .codex_ide
            .as_ref()
            .and_then(|panel| panel.preview_scope(root))
        else {
            return Task::none();
        };
        let target = ReadTarget::codex_reference(path, root, scope.clone());
        self.present_file_preview(session.id, target, true)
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
        let claim_keyboard = confirm || target.document_page.is_some();
        let mut page = Page::new(session_id, token, target, confirm, self.win_size.height);
        // Esc should return a CLI user to the original terminal width,
        // without hiding a Files panel that was already open.
        page.close_inspector = !confirm
            && claim_keyboard
            && (!self.reference_inspector_visible()
                || self
                    .file_preview
                    .page
                    .as_ref()
                    .is_some_and(|previous| previous.close_inspector));
        self.file_preview.page = Some(page);
        self.show_file_inspector();
        if claim_keyboard {
            self.file_preview.keyboard_owner =
                KeyboardOwner::capture(self.owner_window, self.sessions.get(self.active), token);
            self.sync_file_preview_keyboard_owner();
        }
        let mut task = Task::none();
        if self.file_preview.owns_keyboard() {
            // Clear any earlier chrome focus while the preview owns input.
            task = Self::focus_terminal_input_widget();
        }
        if confirm {
            task
        } else {
            Task::batch([task, self.start_file_preview_read(None)])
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

    fn start_file_preview_read(
        &mut self,
        requested_page: Option<PageDestination>,
    ) -> Task<Message> {
        let Some(page) = &mut self.file_preview.page else {
            return Task::none();
        };
        if !page
            .target
            .is_current(&self.sidebar, self.codex_ide.as_ref())
        {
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
        let mut target = page.target.clone();
        if let Some(destination) = requested_page {
            target.document_page = Some(destination.index);
        }
        page.token = token;
        page.begin_read(requested_page);
        page.open_error = None;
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
        if self.file_preview.page.as_ref().is_some_and(|page| {
            !page
                .target
                .is_current(&self.sidebar, self.codex_ide.as_ref())
        }) {
            self.file_preview.close();
        }
        let Some(page) = self.file_preview.accept_completion(session, token, active) else {
            return Task::none();
        };
        let previous = page.target.document_page;
        let previous_visit = page.visit;
        if let Some(destination) = page.take_queued_page(&result) {
            // Skip intermediate pages. Reversing to the visible page also
            // preserves its scroll, selection and search without rereading it.
            return if previous == Some(destination.index)
                && destination
                    .visit()
                    .is_none_or(|visit| visit == previous_visit)
            {
                self.reveal_document_destination(destination)
            } else {
                self.start_file_preview_read(Some(destination))
            };
        }
        let previous_scroll = (page.scroll_x, page.scroll_y);
        if page.finish_read(result) {
            self.reveal_file_preview_line()
        } else if previous != page.target.document_page
            || previous_visit != page.visit
            || previous_scroll != (page.scroll_x, page.scroll_y)
        {
            self.restore_file_preview_scroll()
        } else {
            Task::none()
        }
    }

    // Same-page jumps and a queued reversal both use the visible snapshot.
    fn reveal_document_destination(&mut self, destination: PageDestination) -> Task<Message> {
        let Some(page) = self.file_preview.page.as_mut() else {
            return Task::none();
        };
        if let PageRoute::Source(jump) = destination.route {
            if page.jump_on_visible_page(jump) {
                return self.reveal_file_preview_line();
            }
        } else if page.restore_bookmark(destination) {
            return self.restore_file_preview_scroll();
        }
        Task::none()
    }

    pub(crate) fn update_file_preview(&mut self, token: u64, action: Action) -> Task<Message> {
        if matches!(action, Action::FocusPageNumber) && !self.file_preview.owns_keyboard() {
            return Task::none();
        }
        let document_gesture = matches!(
            action,
            Action::OpenDefault
                | Action::FocusDocument
                | Action::FocusDocumentInput
                | Action::FocusPageNumber
                | Action::Reload
                | Action::DocumentPage(_)
                | Action::TogglePageMark
                | Action::ChoosePageMark(_)
                | Action::EditDocumentPage(_)
                | Action::JumpDocumentPage
                | Action::SelectLine(_)
                | Action::SetZoom(_)
                | Action::ToggleFitActual
                | Action::ToggleCheckerboard
                | Action::ZoomIn
                | Action::ZoomOut
        );
        if (document_gesture
            || matches!(
                action,
                Action::CopyMatchingLines(_)
                    | Action::CopyHits(_, _)
                    | Action::CopyLocation(_)
                    | Action::BeginNumber(..)
                    | Action::Jump(_)
                    | Action::FindNavigate(_)
                    | Action::WorkspaceNavigation(_)
            ))
            && (!self.focused
                || self.overlay_owns_escape()
                || !self.reference_inspector_visible()
                || self.reference_inspector_tab != InspectorTab::Files
                || self.native_enter_ownership.lock().ime_composing())
        {
            return Task::none();
        }
        // Clicking the terminal releases the ticket. Only a fresh gesture
        // inside the same visible document can acquire it again, never a
        // scroll notification, timer or asynchronous completion.
        let owns_keyboard = self.file_preview.owns_keyboard();
        let reclaim = document_gesture && !owns_keyboard && self.terminal_input_unblocked();
        let active = self.sessions.get(self.active);
        let Some(page) = self.file_preview.page.as_mut().filter(|page| {
            page.action_token(&action) == token
                && Some(page.session) == active.map(|session| session.id)
                && page
                    .target
                    .is_current(&self.sidebar, self.codex_ide.as_ref())
        }) else {
            return Task::none();
        };
        let reading = self.file_preview.reader == Some((page.session, page.token));
        if reclaim && page.target.document_page.is_some() {
            self.file_preview.keyboard_owner =
                KeyboardOwner::capture(self.owner_window, active, page.view_token);
        }
        match action {
            Action::FocusDocument => return Self::focus_terminal_input_widget(),
            // A real click in a field has already focused its editor. Reclaim
            // document shortcuts above without sending focus to the PTY.
            Action::FocusDocumentInput => return Task::none(),
            Action::Confirm if matches!(page.phase, Phase::Confirm) => {
                let still_local = active.is_some_and(|session| {
                    !session.managed_remote
                        && !session.transcript_read_only()
                        && session.observed_ssh_command().is_none()
                        // Codex owns an explicitly selected local project.
                        // Its scope and root are checked above, independently
                        // of changes to the background shell's directory.
                        && (page.target.codex_scope.is_some() || session
                            .cwd_cache
                            .clone()
                            .or_else(|| session.cwd())
                            .as_deref()
                            == page.target.base.to_str())
                });
                if !still_local {
                    page.notice =
                        Some("Terminal context changed. Click the file reference again.".into());
                    return Task::none();
                }
                return self.start_file_preview_read(None);
            }
            Action::Reload
                if !reading && matches!(page.phase, Phase::Ready(_) | Phase::Failed(_)) =>
            {
                page.page_input.clear();
                return self.start_file_preview_read(None);
            }
            Action::DocumentPage(step) => {
                if let Some(destination) = page
                    .step_target(step)
                    .and_then(|dest| page.request_page(dest))
                {
                    return self.start_file_preview_read(Some(destination));
                }
            }
            Action::FocusPageNumber => {
                if let Some(number) = page.current_page_number() {
                    page.page_input = number.to_string();
                    let input = page_input_id(page.view_token);
                    return iced::widget::operation::focus(input.clone())
                        .chain(iced::widget::operation::select_all(input));
                }
            }
            Action::EditDocumentPage(input) if page.navigation().is_some() => {
                page.page_input = page_jump_input(&input);
            }
            Action::TogglePageMark if !reading => {
                if let Err(error) = page.toggle_mark() {
                    self.push_toast(error, ToastKind::Warning);
                }
            }
            Action::ChoosePageMark(_) | Action::JumpDocumentPage => {
                let destination = match action {
                    Action::ChoosePageMark(index) if page.mark(index).is_some() => {
                        PageDestination::bookmark(index)
                    }
                    Action::JumpDocumentPage => match page.page_number() {
                        Ok(Some(dest)) => dest,
                        Ok(None) => {
                            page.page_input.clear();
                            return Task::none();
                        }
                        Err(_) => return Task::none(), // Validation is in the field.
                    },
                    _ => return Task::none(),
                };
                if !reading && page.target.document_page == Some(destination.index) {
                    // Clear at submission only. A queued return to this page
                    // can complete after the user has started another draft.
                    page.page_input.clear();
                    return self.reveal_document_destination(destination);
                }
                if let Some(destination) = page.request_page(destination) {
                    return self.start_file_preview_read(Some(destination));
                }
            }
            Action::OpenDefault if !reading => {
                if let Some(path) = page.default_app_path() {
                    page.pending_open = None;
                    page.open_error = None;
                    if active.is_none_or(|session| {
                        session.managed_remote
                            || session.transcript_read_only()
                            || session.observed_ssh_command().is_some()
                    }) {
                        page.open_error = Some("Local session changed. Reopen the preview.".into());
                    } else {
                        match codex_document::open_default(&path) {
                            Ok(request) => page.pending_open = Some(request),
                            Err(error) => page.open_error = Some(error),
                        }
                    }
                }
            }
            Action::Close => return self.close_file_preview_from_input(),
            Action::CopyPath => {
                if let Phase::Ready(preview) = &page.phase {
                    let copied = display_path(&preview.path);
                    self.push_toast("Copied file path", ToastKind::Info);
                    return iced::clipboard::write(copied);
                }
            }
            Action::CopyText if !reading => {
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
            Action::CopyLine(selection) if !reading && page.selection == Some(selection) => {
                if let Some(text) = page.selected_text() {
                    let copied = text.to_owned();
                    let notice = if selection.multiple() {
                        "Copied selected lines"
                    } else {
                        "Copied selected line"
                    };
                    self.push_toast(notice, ToastKind::Info);
                    return iced::clipboard::write(copied);
                }
            }
            Action::CopyMatchingLines(identity) if !reading => {
                if let Some(copied) = page.matching_text(&identity) {
                    let focus = crate::find_focus::refocus(find_input_id(page.view_token));
                    self.push_toast("Copied matching lines", ToastKind::Info);
                    return Task::batch([iced::clipboard::write(copied), focus]);
                }
            }
            Action::CopyHits(part, identity) if !reading => {
                if let Some(text) = page.hit_text(part, &identity) {
                    let focus = crate::find_focus::refocus(find_input_id(page.view_token));
                    let notice = match part {
                        HitCopy::Current => "Copied active match",
                        HitCopy::All => "Copied all matches",
                    };
                    self.push_toast(notice, ToastKind::Info);
                    return Task::batch([iced::clipboard::write(text), focus]);
                }
            }
            Action::CopyLocation(identity) if !reading => {
                if let Some(location) = page.location_text(&identity) {
                    let message = if page.navigation().is_some() {
                        "Copied document position"
                    } else {
                        "Copied file location"
                    };
                    self.push_toast(message, ToastKind::Info);
                    return iced::clipboard::write(location);
                }
            }
            Action::CopySnippet(snippet) => {
                self.push_toast("Copied code block", ToastKind::Info);
                return iced::clipboard::write(snippet);
            }
            Action::BeginNumber(identity, key) if page.find_open => {
                self.clipboard_key_hold.claim(key);
                if page.snapshot_current
                    && !page.matches.is_empty()
                    && Arc::ptr_eq(&identity, &page.match_identity)
                {
                    page.edit_jump_input("@");
                    let input = line_input_id(page.view_token);
                    return crate::find_focus::refocus(input.clone())
                        .chain(iced::widget::operation::move_cursor_to_end(input));
                }
            }
            Action::EditLine(identity, value)
                if Arc::ptr_eq(&identity, &page.location_identity) =>
            {
                page.edit_jump_input(&value);
            }
            Action::Jump(identity)
                if !reading && Arc::ptr_eq(&identity, &page.location_identity) =>
            {
                match page.jump_to_input() {
                    Ok(()) if page.matches.active().is_some() => {
                        let focus = crate::find_focus::refocus(find_input_id(page.view_token));
                        return Task::batch([self.reveal_file_preview_line(), focus]);
                    }
                    Ok(()) => return self.reveal_file_preview_line(),
                    Err(notice) => page.notice = Some(notice),
                }
            }
            Action::JumpToLine(line) => {
                if let Phase::Ready(preview) = &page.phase {
                    if (1..=preview.lines.len()).contains(&line) {
                        page.set_rendered(false);
                        page.select_line(line);
                        page.matches.clear_active();
                        return self.reveal_file_preview_line();
                    }
                }
            }
            Action::SelectLine(line) if !reading => {
                page.click_line(line, self.modifiers.shift());
            }
            Action::ToggleWrap => {
                page.wrap_enabled = !page.wrap_enabled;
                if page.wrap_enabled {
                    page.scroll_x = 0.0;
                }
                if page.selection.is_some() {
                    return self.reveal_file_preview_line();
                }
            }
            Action::ToggleMarkdown => {
                page.location_identity = Arc::new(());
                page.set_rendered(!page.markdown_rendered);
                if page.markdown_rendered {
                    page.set_find_open(false);
                }
            }
            Action::ToggleOutline => {
                page.outline_open = !page.outline_open;
            }
            Action::ToggleFind => {
                page.set_find_open(!page.find_open);
                if page.find_open {
                    page.set_rendered(false);
                    return iced::widget::operation::focus(find_input_id(page.view_token));
                }
            }
            Action::EditFind(query) if page.find_open => page.edit_find(&query),
            Action::SetMatchCase(case) if page.find_open => {
                page.match_case = case;
                page.update_matches();
                return crate::find_focus::refocus(find_input_id(page.view_token));
            }
            Action::SetWholeWord(word) if page.find_open => {
                page.whole_word = word;
                page.update_matches();
                return crate::find_focus::refocus(find_input_id(page.view_token));
            }
            Action::SetRegex(enabled) if page.find_open => {
                page.use_regex = enabled;
                page.update_matches();
                return crate::find_focus::refocus(find_input_id(page.view_token));
            }
            Action::SetFindSelection(target) if page.find_open && !reading => {
                page.set_find_selection(target);
                return crate::find_focus::refocus(find_input_id(page.view_token));
            }
            Action::WorkspaceNavigation(command)
                if page.find_open || (owns_keyboard && page.navigation().is_some()) =>
            {
                return self.dispatch_command(command).unwrap_or_else(Task::none);
            }
            Action::FindNavigate(movement) if page.find_open => {
                if page.navigate_find(movement) {
                    return self.reveal_file_preview_line();
                }
            }
            Action::Scrolled {
                x,
                y,
                viewport_width,
                viewport_height,
            } => {
                page.scroll_x = x.max(0.0);
                page.scroll_y = y.max(0.0);
                if viewport_width > 40.0 {
                    page.viewport_width = viewport_width;
                }
                if viewport_height > 1.0 {
                    page.viewport_height = viewport_height;
                }
            }
            Action::SetZoom(zoom) => page.zoom = zoom,
            Action::ZoomIn => page.zoom = page.zoom.zoom_in(),
            Action::ZoomOut => page.zoom = page.zoom.zoom_out(),
            Action::ToggleFitActual => page.zoom = page.zoom.toggle_fit_actual(),
            Action::ToggleCheckerboard => page.checkerboard = !page.checkerboard,
            _ => {}
        }
        Task::none()
    }

    fn preview_is_light(&self) -> bool {
        let [r, g, b] = self.theme.ui.window_bg;
        (0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b)) > 140.0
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
        let font = preview.source_font(self.cjk_mono);
        let count = preview.lines.len();
        let Some(selection) = page.selection.filter(|s| s.fits(count)) else {
            return Task::none();
        };
        let stride = row_height + sidebar::SIDEBAR_TREE_ROW_GAP;
        let viewport = page.viewport_height.max(stride);
        let (top, bottom, total) = if page.wrap_enabled {
            let Content::Text(value) = &preview.content else {
                return Task::none();
            };
            let digits = count.to_string().len().max(2);
            let offsets = wrapped_line_offsets(
                value,
                &preview.lines,
                digits,
                font_size,
                row_height,
                page.viewport_width,
            );
            page.scroll_x = 0.0;
            (
                offsets[selection.first() - 1],
                offsets[selection.last()],
                offsets[count],
            )
        } else {
            page.scroll_x = page.reveal_text().map_or(0.0, |(prefix, _)| {
                source_reveal_x(&prefix, font_size, page.viewport_width, font)
            });
            (
                (selection.first() - 1) as f32 * stride,
                selection.last() as f32 * stride,
                count as f32 * stride + SOURCE_BOTTOM_INSET,
            )
        };
        // Center a short selection. For a range taller than the viewport,
        // reveal its first line instead of jumping into the middle.
        let centered = top - (viewport - (bottom - top)) / 2.0;
        let offset = if selection.multiple() {
            centered.min(top)
        } else {
            centered
        };
        page.scroll_y = offset.clamp(0.0, (total - viewport).max(0.0));
        // The estimated offset brings the target line into the virtual list.
        // Once laid out, find the actual wrapped row of the requested glyph.
        if page.wrap_enabled {
            if let Some((prefix, suffix)) = page.reveal_text() {
                let reveal = WrappedColumnReveal {
                    scroll: source_scroll_id(page.view_token),
                    prefix,
                    suffix: suffix.to_owned(),
                    font_size,
                    font,
                    viewport: None,
                    row: None,
                };
                return self
                    .restore_file_preview_scroll()
                    .chain(widget::operate(reveal));
            }
        }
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
        let Some(page) = self.file_preview.page.as_ref().filter(|page| {
            Some(page.session) == active
                && page
                    .target
                    .is_current(&self.sidebar, self.codex_ide.as_ref())
        }) else {
            return self.sidebar_files_view();
        };
        let event = |action| Message::FilePreviewAction(page.action_token(&action), action);
        let light = self.preview_is_light();
        let heading_fg = if light {
            Color::from_rgb8(15, 23, 42)
        } else {
            Color::from_rgb8(238, 244, 255)
        };
        let muted_fg = if light {
            Color::from_rgb8(100, 116, 139)
        } else {
            Color::from_rgb8(142, 160, 188)
        };
        let chrome_size = self.chrome_font_size().max(11.0);
        let control = |label: &'static str, toggled: bool| {
            button(text(label).size(chrome_size - 0.5))
                .padding([4, 8])
                .style(preview_button_style(toggled))
        };
        let shortcut_available = |chord: &str| {
            self.file_preview.owns_keyboard() && self.keybindings.get_command(chord).is_none()
        };
        let shortcut_button = |label: &'static str, chord: &'static str, message| {
            let hint = if shortcut_available(chord) {
                format!("{label}  ·  {chord}")
            } else {
                label.to_owned()
            };
            iced::widget::tooltip(
                control(label, false).on_press_maybe(message),
                text(hint).size(chrome_size - 0.5),
                iced::widget::tooltip::Position::Bottom,
            )
            .style(preview_surface_style)
        };
        let input_focus = || {
            page.target
                .document_page
                .is_some()
                .then(|| event(Action::FocusDocumentInput))
        };
        // Focused native text fields may capture keys before WindowKey.
        let document_shortcut = move |key: &keyboard::Event| {
            if !self.file_preview.owns_keyboard() {
                return None;
            }
            page.document_input_shortcut(&self.keybindings, key)
                .map(event)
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
            container(
                text(filename)
                    .size(chrome_size + 1.5)
                    .color(heading_fg)
                    .width(Length::Fill)
                    .wrapping(text::Wrapping::None)
            )
            .width(Length::Fill)
            .clip(true),
            preview_chip(source_pill, true, light, chrome_size - 2.0),
            control("Close", false).on_press(event(Action::Close)),
        ]
        .spacing(6)
        .align_y(iced::Alignment::Center);

        let mut body = column![header].spacing(6).padding(iced::Padding {
            left: 2.0,
            right: 10.0,
            top: 10.0,
            bottom: 10.0,
        });
        if matches!(page.phase, Phase::Confirm) {
            let exact = page.target.base.join(&page.target.relative);
            let mut disclosure = column![
                text(if page.target.codex_scope.is_some() {
                    "Confirm the local Codex project file before reading."
                } else {
                    "Confirm that the terminal reference belongs to this computer before reading."
                })
                .size(chrome_size),
                text(display_path(&exact))
                    .size(chrome_size - 0.5)
                    .font(iced::Font::MONOSPACE)
                    .color(heading_fg),
            ]
            .spacing(8);
            if let Some(location) = page.target.location {
                disclosure = disclosure.push(
                    text(location_label(location.line, location.column))
                        .size(chrome_size - 0.5)
                        .color(muted_fg),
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
                disclosure =
                    disclosure.push(preview_banner(notice, true, light, chrome_size - 0.5));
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
            .color(muted_fg);
        let reading = self.file_preview.reader == Some((page.session, page.token));
        let mut details = column![iced::widget::tooltip(
            path_hint,
            text(display_path(&path)).size(11.5),
            iced::widget::tooltip::Position::Bottom,
        )
        .style(preview_surface_style)]
        .spacing(4);
        if reading && page.pending_turn.is_none() && matches!(page.phase, Phase::Ready(_)) {
            details = details.push(preview_banner(
                "Reloading file…",
                false,
                light,
                chrome_size - 1.0,
            ));
        }
        if let Some(notice) = &page.notice {
            details = details.push(preview_banner(notice, true, light, chrome_size - 1.0));
        }
        if let Some(error) = &page.open_error {
            details = details.push(preview_banner(error, true, light, chrome_size - 1.0));
        }
        body = body.push(details);
        if page.default_app_path().is_some() {
            let mut open = row![shortcut_button(
                "Open in default app",
                "Ctrl+O",
                (!reading).then(|| event(Action::OpenDefault))
            )]
            .spacing(4);
            let turn = |step| {
                page.step_target(step)
                    .map(|_| event(Action::DocumentPage(step)))
            };
            if page.navigation().is_some() {
                open = open.push(
                    row![
                        shortcut_button("Back", "Alt+Left", turn(PageStep::Back)),
                        shortcut_button("Forward", "Alt+Right", turn(PageStep::Forward)),
                    ]
                    .spacing(4),
                );
            }
            let mut actions = column![open.wrap()].spacing(4);
            if let Phase::Ready(Preview {
                document: Some(doc),
                ..
            }) = &page.phase
            {
                if doc.pages > 1 {
                    let mut hint = String::from(
                        "Enter a page, .+2 or .-2 to move by two,\n50% for halfway, $ for the last page, or #2 for bookmark 2\n3:12 for page 3 line 12, 3:12:5 for column 5, 3:12-16 for a range",
                    );
                    if shortcut_available("ctrl+j") {
                        hint.push_str("\nCtrl+J  ·  Select page number");
                    }
                    if shortcut_available("alt+home") {
                        hint.push_str("\nAlt+Home  ·  First page");
                    }
                    if shortcut_available("alt+end") {
                        hint.push_str("\nAlt+End  ·  Last page");
                    }
                    // Changing the banner height during a turn would move
                    // the buttons away from a second click.
                    let placeholder = match page.pending_turn {
                        Some(turn) => format!("{}…", turn.destination.index + 1),
                        None => (doc.index + 1).to_string(),
                    };
                    let number = crate::find_focus::query_input(
                        page_input_id(page.view_token),
                        &page.page_input,
                        text_input(&placeholder, &page.page_input)
                            .width(Length::Fixed(86.0))
                            .padding([4, 6])
                            .size(chrome_size - 0.5)
                            .on_input(move |s| event(Action::EditDocumentPage(s))),
                        Some(Box::new(move |key| {
                            if preview_enter(key) {
                                Some(event(Action::JumpDocumentPage))
                            } else {
                                document_shortcut(key)
                            }
                        })),
                        !self.overlay_owns_escape(),
                        input_focus(),
                    );
                    let pager = row![
                        shortcut_button("Prev", "Alt+PageUp", turn(PageStep::Previous)),
                        iced::widget::tooltip(
                            number,
                            text(hint).size(chrome_size - 0.5),
                            iced::widget::tooltip::Position::Bottom,
                        )
                        .style(preview_surface_style),
                        text(format!("/ {}", doc.pages))
                            .size(chrome_size - 1.0)
                            .color(muted_fg),
                        shortcut_button("Next", "Alt+PageDown", turn(PageStep::Next))
                    ]
                    .spacing(6)
                    .align_y(iced::Alignment::Center);
                    let marked = page.mark(doc.index).is_some();
                    let label = if marked { "Unmark" } else { "Mark" };
                    let mut help = if marked {
                        String::from("Remove this page bookmark")
                    } else {
                        String::from("Bookmark this page and reading position")
                    };
                    for (key, hint) in [
                        ("alt+m", "Alt+M  ·  Toggle bookmark"),
                        ("shift+alt+pageup", "Alt+Shift+PageUp  ·  Previous bookmark"),
                        ("shift+alt+pagedown", "Alt+Shift+PageDown  ·  Next bookmark"),
                    ] {
                        if shortcut_available(key) {
                            help.push('\n');
                            help.push_str(hint);
                        }
                    }
                    let mark = iced::widget::tooltip(
                        control(label, marked).on_press_maybe(
                            (!reading && page.snapshot_current)
                                .then(|| event(Action::TogglePageMark)),
                        ),
                        text(help).size(chrome_size - 0.5),
                        iced::widget::tooltip::Position::Bottom,
                    )
                    .style(preview_surface_style);
                    let mut marks = row![mark].spacing(4).align_y(iced::Alignment::Center);
                    if !page.marks.is_empty() {
                        let choices = page
                            .marks
                            .iter()
                            .enumerate()
                            .map(|(i, saved)| MarkChoice {
                                ordinal: i + 1,
                                index: saved.index,
                            })
                            .collect::<Vec<_>>();
                        marks = marks.push(
                            pick_list(choices, None::<MarkChoice>, move |choice| {
                                event(Action::ChoosePageMark(choice.index))
                            })
                            .placeholder(format!("Bookmarks ({})", page.marks.len()))
                            .padding([4, 6])
                            .text_size(chrome_size - 0.5),
                        );
                    }
                    // A button held during a page turn must not toggle the
                    // new page. Keep this reset separate from the jump field.
                    let marks = crate::widget_identity_scope::scope_key(
                        (page.token, reading, doc.index, marked),
                        marks,
                    );
                    let position = crate::widget_identity_scope::scope(
                        page.location_identity.clone(),
                        shortcut_button(
                            "Copy position",
                            "Ctrl+Alt+Y",
                            (!reading && page.location_target().is_some()).then(|| {
                                event(Action::CopyLocation(page.location_identity.clone()))
                            }),
                        ),
                    );
                    actions = actions.push(
                        row![pager, marks, position]
                            .spacing(6)
                            .align_y(iced::Alignment::Center)
                            .wrap(),
                    );
                    if let Err(error) = page.page_number() {
                        actions =
                            actions.push(preview_banner(&error, true, light, chrome_size - 1.0));
                    }
                }
            }
            body = body.push(crate::widget_identity_scope::scope_key(
                page.view_token,
                actions,
            ));
        }

        match &page.phase {
            Phase::Reading => body
                .push(preview_banner("Reading file…", false, light, chrome_size))
                .into(),
            Phase::Failed(error) => {
                let body = body.push(shortcut_button(
                    "Retry",
                    "Ctrl+R",
                    Some(event(Action::Reload)),
                ));
                if let Some(error) = error {
                    body.push(preview_banner(error, true, light, chrome_size - 0.5))
                        .into()
                } else {
                    body.into()
                }
            }
            Phase::Ready(preview) => {
                let lang = preview.language();
                let mut tools = row![
                    shortcut_button(
                        "Reload",
                        "Ctrl+R",
                        (!reading).then(|| event(Action::Reload))
                    ),
                    control("Copy path", false).on_press(event(Action::CopyPath)),
                ]
                .spacing(4);
                match &preview.content {
                    Content::Text(value) => {
                        let meta = row![
                            preview_chip(
                                preview
                                    .document
                                    .as_ref()
                                    .filter(|_| preview.extracted())
                                    .map_or_else(
                                        || lang.label(&preview.path).to_string(),
                                        |d| d.label.clone()
                                    ),
                                true,
                                light,
                                chrome_size - 2.0
                            ),
                            preview_chip(
                                format_byte_size(value.len()),
                                false,
                                light,
                                chrome_size - 2.0
                            ),
                            preview_chip(
                                format!("{} lines", preview.lines.len()),
                                false,
                                light,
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
                            if !page.outline.is_empty() {
                                tools = tools.push(
                                    control("Outline", page.outline_open)
                                        .on_press(event(Action::ToggleOutline)),
                                );
                            }
                            if !page.markdown_rendered {
                                tools = tools.push(
                                    control("Wrap", page.wrap_enabled)
                                        .on_press(event(Action::ToggleWrap)),
                                );
                            }
                        }
                        let copy_label = if page.selection.is_some_and(LineSelection::multiple) {
                            "Copy lines"
                        } else {
                            "Copy line"
                        };
                        let copy_selection = page.selection.filter(|s| {
                            !reading && !value.is_empty() && s.fits(preview.lines.len())
                        });
                        let location_key = page.navigation().is_none()
                            && self.keybindings.get_command("ctrl+alt+y").is_none();
                        let copy_location =
                            move || event(Action::CopyLocation(page.location_identity.clone()));
                        let location_shortcut = move |key: &keyboard::Event| {
                            let keyboard::Event::KeyPressed { key, modifiers, .. } = key else {
                                return None;
                            };
                            (location_key
                                && *modifiers
                                    == (keyboard::Modifiers::CTRL | keyboard::Modifiers::ALT)
                                && crate::find_focus::is_copy_key(key))
                            .then(copy_location)
                        };
                        tools = tools
                            .push(
                                control("Copy text", false)
                                    .on_press_maybe((!reading).then(|| event(Action::CopyText))),
                            )
                            .push(control(copy_label, false).on_press_maybe(
                                copy_selection.map(|s| event(Action::CopyLine(s))),
                            ));
                        if page.navigation().is_none()
                            && !page.markdown_rendered
                            && !preview.extracted()
                        {
                            let ready = !reading && page.location_target().is_some();
                            let hint = if !ready {
                                "Select a valid location in the current file."
                            } else if location_key {
                                "Copy path:line[:column] or path#L1-L3\nCtrl+Alt+Y in Go to line or Find"
                            } else {
                                "Copy path:line[:column] or path#L1-L3"
                            };
                            tools = tools.push(crate::widget_identity_scope::scope(
                                page.location_identity.clone(),
                                iced::widget::tooltip(
                                    control("Copy location", false)
                                        .on_press_maybe(ready.then(copy_location)),
                                    text(hint).size(chrome_size - 0.5),
                                    iced::widget::tooltip::Position::Bottom,
                                )
                                .style(preview_surface_style),
                            ));
                        }
                        // Do not transfer a held press to new content or a
                        // different range when a reload completes.
                        body = body.push(crate::widget_identity_scope::scope_key(
                            (page.token, reading, page.selection),
                            tools.wrap(),
                        ));

                        if page.outline_open && !page.outline.is_empty() {
                            body = body.push(self.file_preview_outline(page, light, chrome_size));
                        }

                        if value.is_empty() {
                            return body
                                .push(text("Empty file").size(chrome_size).color(muted_fg))
                                .into();
                        }
                        if page.markdown_rendered && lang.is_markdown() {
                            return body
                                .push(self.file_preview_markdown(page, light, chrome_size))
                                .height(Length::Fill)
                                .into();
                        }
                        let jump = move || event(Action::Jump(page.location_identity.clone()));
                        let line_input = crate::find_focus::query_input(
                            line_input_id(page.view_token),
                            page.jump_input(),
                            text_input(
                                if page.find_open {
                                    "Line or @N"
                                } else {
                                    "Line or range"
                                },
                                page.jump_input(),
                            )
                            .size(chrome_size - 0.5)
                            .width(Length::Fixed(104.0))
                            .on_input(move |value| {
                                event(Action::EditLine(page.location_identity.clone(), value))
                            }),
                            Some(Box::new(move |key| {
                                if preview_enter(key)
                                    || matches!(key, keyboard::Event::KeyPressed {
                                    repeat: true, physical_key, ..
                                } if self.clipboard_key_hold.held() == Some(*physical_key))
                                {
                                    // query_input captures repeats without publishing.
                                    Some(jump())
                                } else {
                                    location_shortcut(key).or_else(|| document_shortcut(key))
                                }
                            })),
                            !self.overlay_owns_escape(),
                            input_focus(),
                        );
                        let navigation = row![
                            line_input,
                            crate::widget_identity_scope::scope(page.location_identity.clone(), iced::widget::tooltip(
                                control("Go", false).on_press_maybe((!reading).then(jump)),
                                text("Go to line (Ctrl+G)\n@N for match N while Find is open\n42, L42 or #L42\n12:5 for the fifth character on line 12\n8-12, #L8-L12 or #L8-12\n$ for the last line\n.+N or .-N from the first selected line\nShift+click to extend a selection")
                                    .size(chrome_size - 0.5),
                                iced::widget::tooltip::Position::Bottom,
                            ).style(preview_surface_style)),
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
                            let regex_key = self.keybindings.get_command("alt+r").is_none();
                            let range_key = self.keybindings.get_command("alt+s").is_none();
                            let scoped = page.find_selection.is_some();
                            let can_toggle = !reading && (scoped || copy_selection.is_some());
                            let toggle_selection = move || {
                                event(Action::SetFindSelection(if scoped {
                                    None
                                } else {
                                    copy_selection
                                }))
                            };
                            let copy_key = self.keybindings.get_command("ctrl+shift+y").is_none();
                            let copy_matches = move || {
                                event(Action::CopyMatchingLines(page.match_identity.clone()))
                            };
                            let query = crate::find_focus::query_input(
                                find_input_id(page.view_token),
                                &page.find_query,
                                text_input(
                                    if page.use_regex {
                                        "Regex…"
                                    } else {
                                        "Find in file…"
                                    },
                                    &page.find_query,
                                )
                                .size(chrome_size - 0.5)
                                .width(Length::Fill)
                                .on_input(move |value| event(Action::EditFind(value))),
                                Some(Box::new(move |key| match key {
                                    _ if preview_enter(key) => {
                                        Some(event(Action::FindNavigate(FindMove::Next)))
                                    }
                                    keyboard::Event::KeyPressed {
                                        key: keyboard::Key::Character(ch),
                                        modifiers,
                                        ..
                                    } if regex_key
                                        && *modifiers == keyboard::Modifiers::ALT
                                        && ch.eq_ignore_ascii_case("r") =>
                                    {
                                        Some(event(Action::SetRegex(!page.use_regex)))
                                    }
                                    keyboard::Event::KeyPressed {
                                        key: keyboard::Key::Character(ch),
                                        modifiers,
                                        ..
                                    } if range_key
                                        && *modifiers == keyboard::Modifiers::ALT
                                        && ch.eq_ignore_ascii_case("s") =>
                                    {
                                        Some(toggle_selection())
                                    }
                                    keyboard::Event::KeyPressed { key, modifiers, .. }
                                        if copy_key
                                            && *modifiers
                                                == (keyboard::Modifiers::CTRL
                                                    | keyboard::Modifiers::SHIFT)
                                            && crate::find_focus::is_copy_key(key) =>
                                    {
                                        Some(copy_matches())
                                    }
                                    _ => preview_number_shortcut(&self.keybindings, page, key)
                                        .or_else(|| {
                                            preview_hit_shortcut(&self.keybindings, page, key)
                                        })
                                        .or_else(|| preview_find_motion(&self.keybindings, key))
                                        .map(event)
                                        .or_else(|| location_shortcut(key))
                                        .or_else(|| document_shortcut(key)),
                                })),
                                !self.overlay_owns_escape(),
                                input_focus(),
                            );
                            search = search.push(
                                row![
                                    query,
                                    control("Prev", false).on_press_maybe(
                                        available.then(|| event(Action::FindNavigate(
                                            FindMove::Previous
                                        )))
                                    ),
                                    control("Next", false).on_press_maybe(
                                        available
                                            .then(|| event(Action::FindNavigate(FindMove::Next)))
                                    ),
                                ]
                                .spacing(4)
                                .align_y(iced::Alignment::Center),
                            );
                            search = search.push(
                                row![
                                    checkbox(page.match_case)
                                        .label("Case")
                                        .spacing(5)
                                        .text_size(chrome_size - 1.0)
                                        .on_toggle(move |value| event(Action::SetMatchCase(value))),
                                    checkbox(page.whole_word)
                                        .label("Whole word")
                                        .spacing(5)
                                        .text_size(chrome_size - 1.0)
                                        .on_toggle(move |value| event(Action::SetWholeWord(value))),
                                    iced::widget::tooltip(
                                        checkbox(page.use_regex)
                                            .label("Regex")
                                            .spacing(5)
                                            .text_size(chrome_size - 1.0)
                                            .on_toggle(move |value| event(Action::SetRegex(value))),
                                        text(if regex_key {
                                            "Line-by-line regex (Alt+R in Find)"
                                        } else {
                                            "Line-by-line regex"
                                        })
                                        .size(chrome_size - 0.5),
                                        iced::widget::tooltip::Position::Bottom,
                                    ).style(preview_surface_style),
                                    crate::widget_identity_scope::scope_key(
                                        (page.token, reading, page.selection, page.find_selection),
                                        iced::widget::tooltip(
                                            checkbox(scoped)
                                                .label(match page.find_selection {
                                                    Some(s) if s.multiple() => format!("Lines {}–{}", s.first(), s.last()),
                                                    Some(s) => format!("Line {}", s.first()),
                                                    None => "In selection".into(),
                                                })
                                                .spacing(5)
                                                .text_size(chrome_size - 1.0)
                                                .on_toggle_maybe(can_toggle.then_some(move |_| toggle_selection())),
                                            text(if range_key {
                                                "Search only selected lines (Alt+S in Find)\nUncheck to search the entire file"
                                            } else {
                                                "Search only selected lines\nUncheck to search the entire file"
                                            }).size(chrome_size - 0.5),
                                            iced::widget::tooltip::Position::Bottom,
                                        ).style(preview_surface_style),
                                    ),
                                ]
                                .spacing(12)
                                .wrap(),
                            );
                            if let Some(error) = page.matches.error() {
                                search = search.push(preview_banner(
                                    error,
                                    true,
                                    light,
                                    chrome_size - 1.5,
                                ));
                            } else if !page.find_query.is_empty() {
                                let mut results = row![iced::widget::tooltip(
                                    text(page.matches.status())
                                        .size(chrome_size - 1.5)
                                        .color(muted_fg),
                                    text(preview_find_hint(&self.keybindings))
                                        .size(chrome_size - 1.5),
                                    iced::widget::tooltip::Position::Top,
                                )
                                .style(preview_surface_style)]
                                .spacing(4)
                                .align_y(iced::Alignment::Center);
                                if available {
                                    let count = page.copyable_line_count();
                                    let label = match count {
                                        Ok(1) => "Copy 1 line".to_owned(),
                                        Ok(n) => format!("Copy {n} lines"),
                                        Err(_) => "Copy".to_owned(),
                                    };
                                    let hint = match count {
                                        Err(reason) => reason,
                                        Ok(_) if copy_key => {
                                            "Copy matching lines (Ctrl+Shift+Y in Find)"
                                        }
                                        Ok(_) => "Copy matching lines",
                                    };
                                    let copy_button =
                                        |label: String, hint: &'static str, message| {
                                            let copy = button(text(label).size(chrome_size - 1.5))
                                                .padding([1, 4])
                                                .style(preview_button_style(false))
                                                .on_press_maybe(message);
                                            crate::widget_identity_scope::scope(
                                                page.match_identity.clone(),
                                                iced::widget::tooltip(
                                                    copy,
                                                    text(hint).size(chrome_size - 1.5),
                                                    iced::widget::tooltip::Position::Bottom,
                                                )
                                                .style(preview_surface_style),
                                            )
                                        };
                                    results = results.push(copy_button(
                                        label,
                                        hint,
                                        count.ok().map(|_| copy_matches()),
                                    ));
                                    let all_key = self
                                        .keybindings
                                        .get_command(HitCopy::All.binding())
                                        .is_none();
                                    let hits = page.matches.copyable_hits();
                                    let hint = match hits {
                                        _ if !page.snapshot_current => {
                                            "Reload the file before copying matches."
                                        }
                                        Err(reason) => reason,
                                        Ok(_) if all_key => HitCopy::All.shortcut(),
                                        Ok(_) => "Copy all matches, one per line",
                                    };
                                    let copy = (!reading && page.snapshot_current && hits.is_ok())
                                        .then(|| {
                                            event(Action::CopyHits(
                                                HitCopy::All,
                                                page.match_identity.clone(),
                                            ))
                                        });
                                    results =
                                        results.push(copy_button("Copy hits".into(), hint, copy));
                                }
                                search = search.push(results.wrap());
                            }
                        }
                        body.push(search)
                            .push(
                                text(source_status(page, preview.lines.len()))
                                    .size(chrome_size - 1.5)
                                    .color(muted_fg),
                            )
                            .push(self.file_preview_source(page, preview, value, lang, light))
                            .height(Length::Fill)
                            .into()
                    }
                    Content::Image {
                        handle,
                        width,
                        height,
                    } => {
                        let ext = preview
                            .document
                            .as_ref()
                            .map(|doc| doc.label.clone())
                            .unwrap_or_else(|| {
                                preview
                                    .path
                                    .extension()
                                    .and_then(|s| s.to_str())
                                    .map(|s| s.to_ascii_uppercase())
                                    .unwrap_or_else(|| "IMAGE".into())
                            });
                        let mut meta = row![
                            preview_chip(ext, true, light, chrome_size - 2.0),
                            preview_chip(
                                format!("{width} × {height} px"),
                                false,
                                light,
                                chrome_size - 2.0
                            ),
                        ]
                        .spacing(4);
                        let mp = (*width as f64 * *height as f64) / 1_000_000.0;
                        if mp >= 0.1 {
                            meta = meta.push(preview_chip(
                                format!("{mp:.1} MP"),
                                false,
                                light,
                                chrome_size - 2.0,
                            ));
                        }
                        let meta = meta.wrap();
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
                            control(
                                if page.zoom == ImageZoom::Fit {
                                    "100%"
                                } else {
                                    "Fit"
                                },
                                false,
                            )
                            .on_press(event(Action::ToggleFitActual)),
                            control("Grid", page.checkerboard)
                                .on_press(event(Action::ToggleCheckerboard)),
                        ]
                        .spacing(4)
                        .wrap();
                        let filter = if page.zoom.is_pixelated() {
                            iced::widget::image::FilterMethod::Nearest
                        } else {
                            iced::widget::image::FilterMethod::Linear
                        };
                        let image = iced::widget::image(handle.clone()).filter_method(filter);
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
                        let stage = crate::widget_identity_scope::scope_key(
                            (page.view_token, page.target.document_page),
                            stage,
                        );
                        let framed = container(stage)
                            .padding(4)
                            .width(Length::Fill)
                            .height(Length::Fill)
                            .style(preview_surface_style);
                        let framed: Element<'_, Message> = if page.target.document_page.is_some() {
                            mouse_area(framed)
                                .on_press(event(Action::FocusDocument))
                                .into()
                        } else {
                            framed.into()
                        };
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

    fn file_preview_outline<'a>(
        &self,
        page: &'a Page,
        light: bool,
        chrome_size: f32,
    ) -> Element<'a, Message> {
        let token = page.token;
        let label_fg = if light {
            Color::from_rgb8(30, 41, 59)
        } else {
            Color::from_rgb8(204, 217, 236)
        };
        let muted_fg = if light {
            Color::from_rgb8(100, 116, 139)
        } else {
            Color::from_rgb8(126, 150, 186)
        };
        let mut list = column![].spacing(2).padding(4);
        for item in &page.outline {
            let indent = f32::from(item.level.saturating_sub(1).min(4)) * 10.0;
            let row_content = row![
                Space::new().width(indent),
                text(item.label.clone())
                    .size(chrome_size - 1.0)
                    .color(label_fg)
                    .width(Length::Fill)
                    .wrapping(text::Wrapping::None),
                text(format!(":{}", item.line))
                    .size(chrome_size - 2.0)
                    .font(iced::Font::MONOSPACE)
                    .color(muted_fg),
            ]
            .spacing(6)
            .align_y(iced::Alignment::Center);
            list = list.push(
                button(row_content)
                    .padding([3, 6])
                    .width(Length::Fill)
                    .style(preview_button_style(false))
                    .on_press(Message::FilePreviewAction(
                        token,
                        Action::JumpToLine(item.line),
                    )),
            );
        }
        container(scrollable(list).height(Length::Shrink))
            .max_height(150.0)
            .width(Length::Fill)
            .style(preview_surface_style)
            .into()
    }

    fn file_preview_markdown<'a>(
        &self,
        page: &'a Page,
        light: bool,
        chrome_size: f32,
    ) -> Element<'a, Message> {
        let token = page.token;
        let heading_fg = if light {
            Color::from_rgb8(15, 23, 42)
        } else {
            Color::from_rgb8(240, 245, 255)
        };
        let body_fg = if light {
            Color::from_rgb8(51, 65, 85)
        } else {
            Color::from_rgb8(204, 217, 236)
        };
        let muted_fg = if light {
            Color::from_rgb8(100, 116, 139)
        } else {
            Color::from_rgb8(142, 160, 188)
        };
        let quote_fg = if light {
            Color::from_rgb8(71, 85, 105)
        } else {
            Color::from_rgb8(170, 190, 216)
        };
        let mut content = column![].spacing(6).padding(8);
        for block in &page.markdown_blocks {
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
                    content = content.push(md_inline_rich_text(heading, size, heading_fg, light));
                }
                MdBlock::Paragraph(body) => {
                    content = content.push(md_inline_rich_text(body, chrome_size, body_fg, light));
                }
                MdBlock::Bullet(item) => {
                    content = content.push(
                        container(md_inline_rich_text(
                            &format!("•  {item}"),
                            chrome_size,
                            body_fg,
                            light,
                        ))
                        .padding(iced::Padding::new(0.0).left(8.0)),
                    );
                }
                MdBlock::Task {
                    checked,
                    text: item,
                } => {
                    let prefix = if *checked { "☑" } else { "☐" };
                    let fg = if *checked { muted_fg } else { body_fg };
                    content = content.push(
                        container(md_inline_rich_text(
                            &format!("{prefix}  {item}"),
                            chrome_size,
                            fg,
                            light,
                        ))
                        .padding(iced::Padding::new(0.0).left(8.0)),
                    );
                }
                MdBlock::Ordered { marker, text: item } => {
                    content = content.push(
                        container(md_inline_rich_text(
                            &format!("{marker}  {item}"),
                            chrome_size,
                            body_fg,
                            light,
                        ))
                        .padding(iced::Padding::new(0.0).left(8.0)),
                    );
                }
                MdBlock::Quote(quote) => {
                    content = content.push(
                        container(md_inline_rich_text(
                            quote,
                            chrome_size - 0.5,
                            quote_fg,
                            light,
                        ))
                        .padding([5, 8])
                        .width(Length::Fill)
                        .style(preview_quote_style),
                    );
                }
                MdBlock::Code { lang, code } => {
                    let tag = if lang.is_empty() {
                        "code"
                    } else {
                        lang.as_str()
                    };
                    let code_header = row![
                        text(tag.to_owned())
                            .size(chrome_size - 2.0)
                            .color(muted_fg)
                            .width(Length::Fill),
                        button(text("Copy").size(chrome_size - 2.0))
                            .padding([2, 6])
                            .style(preview_button_style(false))
                            .on_press(Message::FilePreviewAction(
                                token,
                                Action::CopySnippet(code.clone()),
                            )),
                    ]
                    .align_y(iced::Alignment::Center);
                    let code_el = md_code_rich_text(code, lang, chrome_size - 0.5, light);
                    let card = column![
                        code_header,
                        scrollable(code_el)
                            .direction(scrollable::Direction::Horizontal(
                                scrollable::Scrollbar::default(),
                            ))
                            .width(Length::Fill),
                    ]
                    .spacing(4);
                    content = content.push(
                        container(card)
                            .padding(8)
                            .width(Length::Fill)
                            .style(preview_code_block_style),
                    );
                }
                MdBlock::Table { headers, rows } => {
                    let mut table_col = column![].spacing(4);
                    let mut head_row = row![].spacing(10);
                    for head in headers {
                        head_row = head_row.push(
                            container(md_inline_rich_text(
                                head,
                                chrome_size - 0.5,
                                heading_fg,
                                light,
                            ))
                            .width(Length::FillPortion(1)),
                        );
                    }
                    table_col = table_col.push(head_row).push(
                        container(Space::new().height(1.0).width(Length::Fill))
                            .style(preview_rule_style),
                    );
                    for cells in rows {
                        let mut r = row![].spacing(10);
                        for cell in cells {
                            r = r.push(
                                container(md_inline_rich_text(
                                    cell,
                                    chrome_size - 0.5,
                                    body_fg,
                                    light,
                                ))
                                .width(Length::FillPortion(1)),
                            );
                        }
                        table_col = table_col.push(r);
                    }
                    content = content.push(
                        container(table_col)
                            .padding(6)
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
        container(
            scrollable(content)
                .id(source_scroll_id(page.view_token))
                .on_scroll(preview_scrolled(token))
                .height(Length::Fill),
        )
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
        light: bool,
    ) -> Element<'a, Message> {
        let row_height = self.preview_line_height();
        let font_size = self.chrome_font_size().max(12.0);
        let font = preview.source_font(self.cjk_mono);
        let digits = preview.lines.len().to_string().len().max(2);
        let (start, count, pad_top, pad_bottom) = if page.wrap_enabled {
            wrapped_tree_window(
                value,
                &preview.lines,
                digits,
                font_size,
                row_height,
                page.viewport_width,
                page.scroll_y,
                page.viewport_height,
            )
        } else {
            sidebar::sidebar_tree_window(
                page.scroll_y,
                page.viewport_height,
                preview.lines.len(),
                row_height,
            )
        };
        let active = page.matches.active();
        let token = page.token;
        let wrapping = if page.wrap_enabled {
            text::Wrapping::WordOrGlyph
        } else {
            text::Wrapping::None
        };
        let mut lines = column![Space::new().height(pad_top)];
        let selection = page.selection.filter(|s| s.fits(preview.lines.len()));
        for index in start..start + count {
            let line = source_line(value, &preview.lines, index);
            let row = index + 1;
            let is_selected = selection.is_some_and(|s| (s.first()..=s.last()).contains(&row));
            let hits = if page.find_open {
                page.matches.hits(Some(row))
            } else {
                &[]
            };
            let gutter_color = if is_selected {
                if light {
                    Color::from_rgb8(180, 83, 9)
                } else {
                    Color::from_rgb8(255, 209, 122)
                }
            } else if light {
                Color::from_rgb8(148, 163, 184)
            } else {
                Color::from_rgb8(104, 122, 148)
            };
            let mut spans = vec![span(format!("{row:>digits$} │ ")).color(gutter_color)];
            let selected_col = page.column_range(row, line);
            let entry_state = page.line_states.get(index).copied().unwrap_or_default();
            push_highlighted_spans(
                &mut spans,
                line,
                lang,
                entry_state,
                light,
                hits,
                active,
                selected_col,
            );
            let label = rich_text::<(), Message, _, _>(table_spans(spans, font, font_size))
                .size(font_size)
                .font(font.face)
                .wrapping(wrapping);
            let mut row_box = container(label)
                .padding(SOURCE_LINE_PADDING)
                .width(if page.wrap_enabled {
                    Length::Fill
                } else {
                    Length::Shrink
                })
                .align_y(iced::alignment::Vertical::Center);
            if !page.wrap_enabled {
                row_box = row_box.height(row_height + sidebar::SIDEBAR_TREE_ROW_GAP);
            } else if is_selected && selection.is_some_and(|s| !s.multiple()) {
                row_box = row_box.id(WRAPPED_TARGET_ID);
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
        let pad_bottom = if page.wrap_enabled {
            pad_bottom
        } else {
            pad_bottom + SOURCE_BOTTOM_INSET
        };
        let scroll = scrollable(lines.push(Space::new().height(pad_bottom)))
            .id(source_scroll_id(page.view_token))
            .direction(if page.wrap_enabled {
                vertical_only()
            } else {
                both_axes()
            })
            .width(Length::Fill)
            .height(Length::Fill)
            .on_scroll(preview_scrolled(token));
        container(scroll)
            .padding(4)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(preview_surface_style)
            .into()
    }
}

fn wrapped_line_offsets(
    value: &str,
    lines: &[usize],
    digits: usize,
    font_size: f32,
    row_height: f32,
    viewport_width: f32,
) -> Vec<f32> {
    let char_w = (font_size * 0.62).max(6.0);
    let usable = (viewport_width - 30.0).max(80.0);
    let cols = ((usable / char_w).floor() as usize).max(12);
    let gutter_cols = digits + 3;
    let mut offsets = Vec::with_capacity(lines.len() + 1);
    let mut y = 0.0_f32;
    offsets.push(0.0);
    for idx in 0..lines.len() {
        let line = source_line(value, lines, idx);
        let visual_cols = gutter_cols + line.chars().count();
        let rows = visual_cols.div_ceil(cols).max(1) as f32;
        y += rows * row_height + sidebar::SIDEBAR_TREE_ROW_GAP;
        offsets.push(y);
    }
    offsets
}

#[allow(clippy::too_many_arguments)]
fn wrapped_tree_window(
    value: &str,
    lines: &[usize],
    digits: usize,
    font_size: f32,
    row_height: f32,
    viewport_width: f32,
    scroll_y: f32,
    viewport_height: f32,
) -> (usize, usize, f32, f32) {
    let total = lines.len();
    if total == 0 {
        return (0, 0, 0.0, 0.0);
    }
    let offsets = wrapped_line_offsets(value, lines, digits, font_size, row_height, viewport_width);
    let total_height = offsets[total];
    let overscan = 10usize;
    let first = offsets
        .partition_point(|&y| y <= scroll_y)
        .saturating_sub(1)
        .saturating_sub(overscan);
    let last = (offsets.partition_point(|&y| y < scroll_y + viewport_height.max(120.0)) + overscan)
        .min(total);
    let start = first.min(total - 1);
    let end = last.max(start + 1).min(total);
    let pad_top = offsets[start];
    let pad_bottom = (total_height - offsets[end]).max(0.0);
    (start, end - start, pad_top, pad_bottom)
}

fn md_inline_rich_text<'a>(
    text: &str,
    size: f32,
    base_fg: Color,
    light: bool,
) -> Element<'a, Message> {
    let heading_fg = if light {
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
    for item in parse_markdown_inlines(text) {
        match item {
            MdInline::Plain(s) => spans.push(span(s).color(base_fg)),
            MdInline::Bold(s) => spans.push(span(s).color(heading_fg).font(iced::Font {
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

fn md_code_rich_text<'a>(
    code: &'a str,
    lang_tag: &str,
    size: f32,
    light: bool,
) -> Element<'a, Message> {
    let default_fg = if light {
        Color::from_rgb8(30, 41, 59)
    } else {
        Color::from_rgb8(204, 222, 248)
    };
    let Some(lang) = Language::from_fence_tag(lang_tag) else {
        return text(code)
            .size(size)
            .font(iced::Font::MONOSPACE)
            .color(default_fg)
            .wrapping(text::Wrapping::None)
            .into();
    };
    let mut spans: Vec<iced::widget::text::Span<'a, (), iced::Font>> = Vec::new();
    let mut state = LineLexState::default();
    for (idx, line) in code.split('\n').enumerate() {
        if idx > 0 {
            spans.push(span("\n").color(default_fg));
        }
        state = push_highlighted_spans(&mut spans, line, lang, state, light, &[], None, None);
    }
    rich_text::<(), Message, _, _>(spans)
        .size(size)
        .font(iced::Font::MONOSPACE)
        .wrapping(text::Wrapping::None)
        .into()
}

fn is_light_iced_theme(theme: &iced::Theme) -> bool {
    let bg = theme.palette().background;
    (0.299 * bg.r + 0.587 * bg.g + 0.114 * bg.b) > 0.55
}

fn clamp_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[allow(clippy::too_many_arguments)]
fn push_highlighted_spans<'a>(
    spans: &mut Vec<iced::widget::text::Span<'a, (), iced::Font>>,
    line: &'a str,
    lang: Language,
    mut entry_state: LineLexState,
    light: bool,
    hits: &[crate::preview_navigation::Occurrence],
    active: Option<crate::preview_navigation::Occurrence>,
    selected_col: Option<Range<usize>>,
) -> LineLexState {
    if line.is_empty() {
        return entry_state;
    }
    let tokens = tokenize_line_stateful(line, lang, &mut entry_state);
    let mut cursor = 0usize;
    let mut tok_idx = 0usize;
    let mut hit_idx = 0usize;
    let n = line.len();
    let default_fg = if light {
        Color::from_rgb8(30, 41, 59)
    } else {
        Color::from_rgb8(215, 226, 242)
    };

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
        let col = selected_col.as_ref().filter(|r| r.end > cursor);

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
        // A direct column jump clears the active search hit, but the other
        // matches can remain visible on either side of the target character.
        if col.is_some_and(|r| cursor >= r.start && next <= r.end) {
            spans.push(
                span(chunk)
                    .background(Color::from_rgb8(91, 166, 255))
                    .color(Color::from_rgb8(8, 24, 43)),
            );
        } else if let Some((_, _, hit)) =
            active_hit.filter(|(hs, he, _)| cursor >= *hs && next <= *he)
        {
            let [red, green, blue] = match_background_themed(active == Some(hit), light);
            spans.push(
                span(chunk)
                    .background(Color::from_rgb8(red, green, blue))
                    .color(Color::from_rgb8(35, 23, 8)),
            );
        } else if let Some(tok) = cur_tok.filter(|t| cursor >= t.range.start && next <= t.range.end)
        {
            let [r, g, b] = tok.kind.rgb_for_theme(light);
            spans.push(span(chunk).color(Color::from_rgb8(r, g, b)));
        } else {
            spans.push(span(chunk).color(default_fg));
        }
        cursor = next;
    }
    entry_state
}

fn preview_chip<'a>(label: String, accent: bool, light: bool, size: f32) -> Element<'a, Message> {
    let fg = match (accent, light) {
        (true, true) => Color::from_rgb8(29, 78, 216),
        (false, true) => Color::from_rgb8(51, 65, 85),
        (true, false) => Color::from_rgb8(162, 198, 255),
        (false, false) => Color::from_rgb8(169, 187, 214),
    };
    let bg = match (accent, light) {
        (true, true) => Color::from_rgb8(219, 234, 254),
        (false, true) => Color::from_rgb8(226, 232, 240),
        (true, false) => Color::from_rgb8(28, 45, 74),
        (false, false) => Color::from_rgb8(23, 36, 56),
    };
    let border = match (accent, light) {
        (true, true) => Color::from_rgb8(147, 197, 253),
        (false, true) => Color::from_rgb8(203, 213, 225),
        (true, false) => Color::from_rgb8(68, 100, 156),
        (false, false) => Color::from_rgb8(45, 62, 89),
    };
    container(text(label).size(size).color(fg))
        .padding([2, 6])
        .style(move |_| container::Style {
            background: Some(bg.into()),
            border: iced::Border {
                color: border,
                width: 1.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        })
        .into()
}

fn preview_banner<'a>(
    message: &str,
    is_error: bool,
    light: bool,
    size: f32,
) -> Element<'a, Message> {
    let (fg, bg, border) = match (is_error, light) {
        (true, true) => (
            Color::from_rgb8(153, 27, 27),
            Color::from_rgb8(254, 226, 226),
            Color::from_rgb8(220, 38, 38),
        ),
        (false, true) => (
            Color::from_rgb8(30, 58, 138),
            Color::from_rgb8(219, 234, 254),
            Color::from_rgb8(147, 197, 253),
        ),
        (true, false) => (
            Color::from_rgb8(255, 182, 198),
            Color::from_rgb8(46, 24, 34),
            Color::from_rgb8(122, 54, 74),
        ),
        (false, false) => (
            Color::from_rgb8(198, 214, 238),
            Color::from_rgb8(22, 36, 58),
            Color::from_rgb8(49, 72, 107),
        ),
    };
    container(text(message.to_owned()).size(size).color(fg))
        .padding([5, 8])
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: Some(bg.into()),
            border: iced::Border {
                color: border,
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
    move |theme, status| {
        let light = is_light_iced_theme(theme);
        let disabled = matches!(status, button::Status::Disabled);
        let hovered = matches!(status, button::Status::Hovered);
        let (bg, border_color, text_color) = if light {
            (
                if disabled {
                    Color::from_rgb8(241, 245, 249)
                } else if active {
                    Color::from_rgb8(219, 234, 254)
                } else if hovered {
                    Color::from_rgb8(226, 232, 240)
                } else {
                    Color::from_rgb8(248, 250, 252)
                },
                if disabled {
                    Color::from_rgb8(226, 232, 240)
                } else if active {
                    Color::from_rgb8(59, 130, 246)
                } else if hovered {
                    Color::from_rgb8(148, 163, 184)
                } else {
                    Color::from_rgb8(203, 213, 225)
                },
                if disabled {
                    Color::from_rgb8(148, 163, 184)
                } else if active {
                    Color::from_rgb8(29, 78, 216)
                } else {
                    Color::from_rgb8(30, 41, 59)
                },
            )
        } else {
            (
                if disabled {
                    Color::from_rgb8(20, 31, 48)
                } else if active {
                    Color::from_rgb8(40, 61, 111)
                } else if hovered {
                    Color::from_rgb8(36, 57, 92)
                } else {
                    Color::from_rgb8(24, 38, 59)
                },
                if disabled {
                    Color::from_rgb8(36, 51, 74)
                } else if active {
                    Color::from_rgb8(92, 126, 240)
                } else if hovered {
                    Color::from_rgb8(75, 109, 168)
                } else {
                    Color::from_rgb8(48, 66, 95)
                },
                if disabled {
                    Color::from_rgb8(106, 126, 155)
                } else if active || hovered {
                    Color::from_rgb8(244, 248, 255)
                } else {
                    Color::from_rgb8(205, 219, 240)
                },
            )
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

fn preview_surface_style(theme: &iced::Theme) -> container::Style {
    let light = is_light_iced_theme(theme);
    container::Style {
        background: Some(
            if light {
                Color::from_rgb8(248, 250, 252)
            } else {
                Color::from_rgb8(10, 17, 29)
            }
            .into(),
        ),
        border: iced::Border {
            color: if light {
                Color::from_rgb8(203, 213, 225)
            } else {
                Color::from_rgb8(39, 55, 79)
            },
            width: 1.0,
            radius: 7.0.into(),
        },
        ..Default::default()
    }
}

fn preview_selected_row_style(theme: &iced::Theme) -> container::Style {
    let light = is_light_iced_theme(theme);
    container::Style {
        background: Some(
            if light {
                Color::from_rgba8(59, 130, 246, 0.16)
            } else {
                Color::from_rgba8(64, 98, 168, 0.30)
            }
            .into(),
        ),
        border: iced::Border {
            radius: 3.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn preview_confirm_card_style(theme: &iced::Theme) -> container::Style {
    let light = is_light_iced_theme(theme);
    container::Style {
        background: Some(
            if light {
                Color::from_rgb8(254, 243, 199)
            } else {
                Color::from_rgb8(27, 36, 51)
            }
            .into(),
        ),
        border: iced::Border {
            color: if light {
                Color::from_rgb8(217, 119, 6)
            } else {
                Color::from_rgb8(98, 82, 48)
            },
            width: 1.0,
            radius: 8.0.into(),
        },
        ..Default::default()
    }
}

fn preview_quote_style(theme: &iced::Theme) -> container::Style {
    let light = is_light_iced_theme(theme);
    container::Style {
        background: Some(
            if light {
                Color::from_rgb8(241, 245, 249)
            } else {
                Color::from_rgb8(18, 30, 48)
            }
            .into(),
        ),
        border: iced::Border {
            color: if light {
                Color::from_rgb8(59, 130, 246)
            } else {
                Color::from_rgb8(76, 112, 186)
            },
            width: 1.0,
            radius: 5.0.into(),
        },
        ..Default::default()
    }
}

fn preview_code_block_style(theme: &iced::Theme) -> container::Style {
    let light = is_light_iced_theme(theme);
    container::Style {
        background: Some(
            if light {
                Color::from_rgb8(241, 245, 249)
            } else {
                Color::from_rgb8(7, 13, 23)
            }
            .into(),
        ),
        border: iced::Border {
            color: if light {
                Color::from_rgb8(203, 213, 225)
            } else {
                Color::from_rgb8(40, 56, 82)
            },
            width: 1.0,
            radius: 6.0.into(),
        },
        ..Default::default()
    }
}

fn preview_rule_style(theme: &iced::Theme) -> container::Style {
    let light = is_light_iced_theme(theme);
    container::Style {
        background: Some(
            if light {
                Color::from_rgb8(203, 213, 225)
            } else {
                Color::from_rgb8(45, 62, 89)
            }
            .into(),
        ),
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
        theme: &iced::Theme,
        bounds: iced::Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let (dark, light_tile) = if is_light_iced_theme(theme) {
            (
                Color::from_rgb8(226, 232, 240),
                Color::from_rgb8(241, 245, 249),
            )
        } else {
            (Color::from_rgb8(26, 35, 48), Color::from_rgb8(42, 54, 72))
        };
        frame.fill_rectangle(iced::Point::ORIGIN, bounds.size(), dark);
        let cell = 10.0_f32;
        let cols = (bounds.width / cell).ceil().max(0.0) as usize;
        let rows = (bounds.height / cell).ceil().max(0.0) as usize;
        for r in 0..rows {
            for c in 0..cols {
                if (r + c) % 2 == 0 {
                    frame.fill_rectangle(
                        iced::Point::new(c as f32 * cell, r as f32 * cell),
                        iced::Size::new(cell, cell),
                        light_tile,
                    );
                }
            }
        }
        vec![frame.into_geometry()]
    }
}

const WRAPPED_TARGET_ID: &str = "file-preview-wrapped-target";
// In two-axis mode Iced overlays its 10px horizontal scrollbar. Reserve
// clearance in both the virtual content and the last-line jump offset.
const SOURCE_BOTTOM_INSET: f32 = 14.0;
const SOURCE_LINE_PADDING: iced::Padding = iced::Padding {
    left: 4.0,
    right: 18.0,
    top: 0.0,
    bottom: 0.0,
};

// A wrapped logical line can be many screens tall. Measure only the requested
// line, at the width actually given to its rich text, on explicit navigation.
// Including the suffix lets the shaper move whole words across a wrap boundary.
struct WrappedColumnReveal {
    scroll: Id,
    prefix: String,
    suffix: String,
    font_size: f32,
    font: SourceFont,
    viewport: Option<iced::Rectangle>,
    row: Option<iced::Rectangle>,
}

impl Operation<Message> for WrappedColumnReveal {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<Message>)) {
        operate(self);
    }

    fn scrollable(
        &mut self,
        id: Option<&Id>,
        bounds: iced::Rectangle,
        _content: iced::Rectangle,
        _translation: iced::Vector,
        _state: &mut dyn operation::Scrollable,
    ) {
        if id == Some(&self.scroll) {
            self.viewport = Some(bounds);
        }
    }

    fn container(&mut self, id: Option<&Id>, bounds: iced::Rectangle) {
        if id == Some(&Id::new(WRAPPED_TARGET_ID)) {
            self.row = Some(bounds);
        }
    }

    fn finish(&self) -> operation::Outcome<Message> {
        let (Some(viewport), Some(row)) = (self.viewport, self.row) else {
            return operation::Outcome::None;
        };
        let width = (row.width - SOURCE_LINE_PADDING.x()).max(1.0);
        let Some(center) =
            wrapped_column_center(&self.prefix, &self.suffix, width, self.font_size, self.font)
        else {
            return operation::Outcome::None;
        };
        let y = (row.y - viewport.y + center - viewport.height * 0.5).max(0.0);
        operation::Outcome::Chain(Box::new(operation::scrollable::scroll_to(
            self.scroll.clone(),
            operation::scrollable::AbsoluteOffset {
                x: None,
                y: Some(y),
            },
        )))
    }
}

// Noto CJK gives the table ruler and the decoder's truncation mark two
// Latin cells. Narrow just those runs. Keep the text, byte offsets, span
// colors and selection backgrounds intact for find, copy and navigation.
fn table_spans<'a>(
    spans: Vec<iced::widget::text::Span<'a>>,
    font: SourceFont,
    size: f32,
) -> Vec<iced::widget::text::Span<'a>> {
    if !font.table
        || !matches!(font.face.family, iced::font::Family::Name(name) if name.starts_with("Noto Sans Mono CJK"))
    {
        return spans;
    }
    let mut output = Vec::with_capacity(spans.len());
    for run in spans {
        let std::borrow::Cow::Borrowed(mut text) = run.text else {
            output.push(run);
            continue;
        };
        while !text.is_empty() {
            let mark = text.starts_with(['─', '…']);
            let rest = text.trim_start_matches(|ch| matches!(ch, '─' | '…') == mark);
            let mut part = run.clone();
            part.text = text[..text.len() - rest.len()].into();
            output.push(if mark { part.size(size * 0.5) } else { part });
            text = rest;
        }
    }
    output
}

fn wrapped_column_center(
    prefix: &str,
    suffix: &str,
    width: f32,
    font_size: f32,
    font: SourceFont,
) -> Option<f32> {
    use iced::advanced::text::{Paragraph, Renderer, Shaping, Text, Wrapping};
    let (glyph, tail) = suffix.split_at(suffix.chars().next()?.len_utf8());
    let mut spans = table_spans(vec![span(prefix)], font, font_size);
    let target = spans.len();
    spans.extend(table_spans(vec![span(glyph), span(tail)], font, font_size));
    let paragraph = <iced::Renderer as Renderer>::Paragraph::with_spans(Text {
        content: &spans,
        bounds: iced::Size::new(width, f32::INFINITY),
        size: iced::Pixels(font_size),
        line_height: Default::default(),
        font: font.face,
        align_x: Default::default(),
        align_y: iced::alignment::Vertical::Top,
        shaping: Shaping::Advanced,
        wrapping: Wrapping::WordOrGlyph,
    });
    paragraph
        .span_bounds(target)
        .first()
        .map(|rect| rect.center_y())
}

fn source_reveal_x(value: &str, font_size: f32, viewport_width: f32, font: SourceFont) -> f32 {
    use iced::advanced::text::{Paragraph, Renderer, Shaping, Text, Wrapping};
    let spans = table_spans(vec![span(value)], font, font_size);
    let width = <iced::Renderer as Renderer>::Paragraph::with_spans(Text {
        content: &spans,
        bounds: iced::Size::INFINITE,
        size: iced::Pixels(font_size),
        line_height: Default::default(),
        font: font.face,
        align_x: Default::default(),
        align_y: iced::alignment::Vertical::Top,
        shaping: Shaping::Advanced,
        wrapping: Wrapping::None,
    })
    .min_width();
    // Keep the gutter visible for nearby targets. Leave room to read past
    // distant hits even before the first scroll reports the actual width.
    let context = (viewport_width * 0.4).min(font_size * 8.0);
    (width + SOURCE_LINE_PADDING.left - context).max(0.0)
}

fn source_status(page: &Page, count: usize) -> String {
    let Some(selection) = page.selection else {
        return format!("{count} lines");
    };
    let label = if selection.multiple() {
        format!("Lines {}–{}", selection.first(), selection.last())
    } else {
        let row = selection.first();
        match page.column {
            Some(SelectedColumn::Entered(column)) => {
                if selection.fits(count)
                    && page
                        .selected_text()
                        .and_then(|line| source_column(line, column))
                        .is_none()
                {
                    return format!("Line {row} no longer has column {column} · {count} lines");
                }
                format!("Line {row}, column {column}")
            }
            Some(SelectedColumn::Reported(column)) => location_label(row, Some(column)),
            None => location_label(row, None),
        }
    };
    if selection.fits(count) {
        format!("{label} · {count} lines")
    } else {
        format!("{label} outside this file · {count} lines")
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn text_page(text: &str) -> Page {
        let target = ReadTarget::reference("sample.txt", Path::new("/tmp"), None).unwrap();
        let mut page = Page::new(1, 2, target, false, 600.0);
        page.finish_read(decode_preview(
            text.as_bytes().to_vec(),
            "/tmp/sample.txt".into(),
            None,
            false,
        ));
        page
    }

    #[test]
    fn shift_click_uses_a_fixed_anchor_and_copies_source_order_across_reversals() {
        let mut page = text_page("one\r\n雪\r\nthree\r\nfour\r\nfive");
        page.scroll_y = 17.0;
        // With no prior selection Shift+click establishes the anchor.
        page.click_line(3, true);
        assert_eq!(page.selected_text(), Some("three"));
        for (row, range, text) in [
            (1, "1-3", "one\r\n雪\r\nthree"),
            (2, "2-3", "雪\r\nthree"),
            (5, "3-5", "three\r\nfour\r\nfive"),
            (3, "3", "three"),
            (4, "3-4", "three\r\nfour"),
        ] {
            page.click_line(row, true);
            assert_eq!(page.line_input, range);
            assert_eq!(page.selected_text(), Some(text));
            assert_eq!(page.scroll_y, 17.0);
        }
        page.click_line(5, false);
        assert_eq!(page.line_input, "5");
        page.click_line(4, true);
        assert_eq!(page.selected_text(), Some("four\r\nfive"));
        page.click_line(6, true);
        assert_eq!(page.line_input, "4-5");
    }

    #[test]
    fn shift_click_tracks_a_new_jump_or_find_and_rejects_stale_endpoints() {
        let mut page = text_page("one\ntwo\nthree\nfour\nfive");
        page.click_line(5, false);
        page.select_lines(line_jump_target("#L2-L4", None, 5).unwrap());
        page.click_line(3, true);
        assert_eq!(page.line_input, "2-3");
        page.find_query = "four".into();
        page.update_matches();
        let hit = page.matches.navigate(FindMove::Next, None).unwrap();
        page.select_line(hit.line);
        page.click_line(1, true);
        assert_eq!(page.line_input, "1-4");
        assert_eq!(page.matches.active(), None);
        page.finish_read(Err("unavailable".into()));
        page.click_line(2, true);
        assert_eq!(page.line_input, "2-4");
        // The original anchor disappeared. Do not clamp it to line 3.
        page.finish_read(decode_preview(
            b"a\nb\nc".to_vec(),
            "/tmp/sample.txt".into(),
            None,
            false,
        ));
        assert_eq!(page.selected_text(), None);
        page.click_line(1, true);
        assert_eq!(page.selected_text(), Some("a"));
        assert_eq!(page.line_input, "1");
    }

    #[test]
    fn line_jump_accepts_anchors_offsets_and_absolute_plus_syntax() {
        for input in ["42", "+42", "  #L42 ", "L42", "l42", "#l0042", ".+2"] {
            assert_eq!(
                line_jump_target(input, Some(40), 50),
                Ok(LineSelection::single(42)),
                "{input}"
            );
        }
        assert_eq!(
            line_jump_target(".-39", Some(40), 50),
            Ok(LineSelection::single(1))
        );
        assert_eq!(
            line_jump_target(".+10", Some(40), 50),
            Ok(LineSelection::single(50))
        );
        assert_eq!(
            line_jump_target("$", None, 50),
            Ok(LineSelection::single(50))
        );
        assert_eq!(
            line_jump_target("L1", Some(900), 1),
            Ok(LineSelection::single(1))
        );
    }

    #[test]
    fn line_jump_accepts_inclusive_github_gitlab_and_plain_ranges() {
        for input in ["8-12", " L8-L12 ", "#L8-L12", "#L8-12", "#l08-l012"] {
            let lines = line_jump_target(input, None, 12).unwrap();
            assert_eq!(
                lines,
                LineSelection {
                    anchor: 8,
                    extent: 12
                },
                "{input}"
            );
            assert!(lines.multiple());
        }
        assert_eq!(
            line_jump_target("#L8-L8", None, 8),
            Ok(LineSelection::single(8))
        );
        for input in [
            "0-1",
            "2-1",
            "1-13",
            "1-0",
            "L-L2",
            "#L1-",
            "#L1-#L4",
            "#L2-L3-5",
            "1--2",
            "1-+2",
            "+1-2",
            ".+1-2",
            "$-1",
            "1-18446744073709551616",
        ] {
            assert!(line_jump_target(input, Some(2), 12).is_err(), "{input}");
        }
    }

    #[test]
    fn line_jump_copy_keeps_internal_separators_without_clipping_a_stale_range() {
        let selection = line_jump_target("#L2-L4", None, 4).unwrap();
        for (source, expected) in [
            ("skip\r\n雪\r\n\r\n🌱\r\nskip", Some("雪\r\n\r\n🌱")),
            ("skip\na\r\nb\nc", Some("a\r\nb\nc")),
            ("skip\na\nb\n", Some("a\nb\n")),
            ("skip\na\nb", None),
        ] {
            let preview = decode_preview(
                source.as_bytes().to_owned(),
                "sample.txt".into(),
                None,
                false,
            )
            .unwrap();
            assert_eq!(selection.text(source, &preview.lines), expected);
            assert_eq!(
                LineSelection::single(1).text(source, &preview.lines),
                Some("skip")
            );
        }
        assert_eq!(LineSelection::single(1).text("", &[0]), None);
    }

    #[test]
    fn line_jump_rejects_missing_selection_out_of_bounds_and_partial_locations() {
        for selected in [None, Some(0), Some(11)] {
            assert!(line_jump_target(".-1", selected, 10).is_err());
            assert!(line_jump_target(".+1", selected, 10).is_err());
        }
        for input in [
            "", "0", "+0", "11", "#4", "L", "L+3", "#L3-L", ".+0", ".--3", ".++3", ".+6", ".-5",
            "-1", "３", "$1",
        ] {
            assert!(line_jump_target(input, Some(5), 10).is_err(), "{input}");
        }
        assert!(line_jump_target("$", None, 0).is_err());
        assert!(line_jump_target(".+1", Some(usize::MAX), usize::MAX).is_err());
        assert!(line_jump_target(&format!("{}0", usize::MAX), None, usize::MAX).is_err());
    }

    #[test]
    fn line_jump_rejects_clipped_and_hidden_input_instead_of_jumping_to_a_prefix() {
        let clipped = line_jump_input(&format!("{:031}19", 0));
        assert!(clipped.ends_with('…'));
        assert!(line_jump_target(&clipped, None, 10).is_err());
        for raw in ["1\n", "1\u{202e}2", "1\t2"] {
            assert!(line_jump_target(&line_jump_input(raw), None, 12).is_err());
        }
    }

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

    #[test]
    fn table_width_adjustment_preserves_text_and_highlights() {
        let font = SourceFont {
            face: iced::Font::with_name("Noto Sans Mono CJK SC"),
            table: true,
        };
        let line = "末列… │ ───┼─";
        let runs = table_spans(vec![span(line).color(Color::WHITE)], font, 14.);
        assert_eq!(
            runs.iter().map(|s| s.text.as_ref()).collect::<String>(),
            line
        );
        assert!(runs.iter().all(|s| s.color == Some(Color::WHITE)));
        assert!(runs
            .iter()
            .any(|s| s.text == "───" && s.size == Some(iced::Pixels(7.))));
        let mono = SourceFont {
            face: iced::Font::MONOSPACE,
            table: true,
        };
        assert_eq!(table_spans(vec![span(line)], mono, 14.).len(), 1);
    }

    #[test]
    fn cjk_tables_share_a_primary_font_for_cells_and_column_navigation() {
        let preview = |label: &str, value: &str| {
            Preview::new(
                PathBuf::from("data.csv"),
                Content::Text(value.into()),
                None,
                Some(DocumentPage {
                    label: label.into(),
                    index: 0,
                    pages: 1,
                }),
            )
        };
        let named = iced::Font::with_name("Noto Sans Mono CJK SC");
        for label in [
            "CSV · 1–200",
            "TSV",
            "TAB",
            "PSV",
            "XLSX · sheet",
            "ODS · sheet",
            "SQLite · table",
            "ZIP · 1–200 / 281 · part 2/2 · bytes / name",
            "CBZ · bytes / name",
            "TGZ · bytes / name",
        ] {
            let table = preview(label, "ID │ City\n01 │ 杭州");
            assert_eq!(table.source_font(Some(named)).face, named);
            assert_eq!(
                table.source_font(None).face,
                crate::terminal_view::native_editor_glyph_font(
                    iced::Font::MONOSPACE,
                    "中",
                    false,
                    false
                )
            );
        }
        for (label, text) in [
            ("Source", "杭州"),
            ("CSV", "ID │ City"),
            ("JSON", "杭州"),
            ("ZIP · bytes / name", "42 file.txt"),
            ("CBZ · unavailable", "杭州"),
        ] {
            assert_eq!(
                preview(label, text).source_font(Some(named)).face,
                iced::Font::MONOSPACE
            );
        }
    }

    #[test]
    fn dense_cjk_pages_use_the_fallback_face_without_narrowing_punctuation() {
        let named = iced::Font::with_name("Noto Sans Mono CJK SC");
        let style = |text: String, label: Option<&str>| {
            Preview::new(
                PathBuf::from("field.txt"),
                Content::Text(text),
                None,
                label.map(|label| DocumentPage {
                    label: label.into(),
                    index: 1,
                    pages: 3,
                }),
            )
            .source_font(Some(named))
        };
        for (text, label) in [
            ("山".repeat(128), None),
            ("山\n".repeat(128), Some("Source · paged")),
            ("あカ".repeat(64), Some("EPUB · text")),
            ("서울".repeat(64), Some("iCalendar · Event")),
        ] {
            let font = style(text, label);
            assert_eq!(font.face, named);
            let line = "序章 ── 山野……";
            let spans = table_spans(vec![span(line)], font, 14.);
            assert_eq!(spans.len(), 1);
            assert_eq!(spans[0].text, line);
            assert_eq!(spans[0].size, None);
        }
        for text in ["山".repeat(127), "abcd".repeat(1000), "café".repeat(500)] {
            assert_eq!(style(text, None).face, iced::Font::MONOSPACE);
        }
    }

    #[test]
    fn horizontal_reveal_keeps_nearby_line_numbers_and_reaches_distant_columns() {
        let font = SourceFont {
            face: iced::Font::MONOSPACE,
            table: false,
        };
        assert_eq!(source_reveal_x(" 4 │ ab中", 14.0, 260.0, font), 0.0);
        let long = "12 │ ".to_owned() + &"a".repeat(1500);
        let narrow = source_reveal_x(&long, 14.0, 160.0, font);
        let wide = source_reveal_x(&long, 14.0, 460.0, font);
        assert!(narrow > wide && wide > 1000.0);
    }

    #[test]
    fn wrapped_column_uses_visual_rows_and_actual_width() {
        let font = SourceFont {
            face: iced::Font::MONOSPACE,
            table: false,
        };
        let prefix = "word ".repeat(100);
        let first = wrapped_column_center(" 1 │ ", &prefix, 140.0, 14.0, font).unwrap();
        let last = wrapped_column_center(&prefix, "雪 trailing text", 140.0, 14.0, font).unwrap();
        let wider = wrapped_column_center(&prefix, "雪 trailing text", 280.0, 14.0, font).unwrap();
        assert!(last > wider && wider > first);
        assert!(wrapped_column_center(&prefix, "", 140.0, 14.0, font).is_none());
    }

    #[test]
    fn line_jump_to_column_reveals_unicode_and_preserves_line_copy() {
        let mut page = text_page("head\r\na雪🗂z\r\ntail");
        page.find_open = true;
        page.find_query = "雪🗂".into();
        page.update_matches();
        assert!(page.matches.navigate(FindMove::Next, None).is_some());
        for input in ["2:3", "L2:3", " #L02:03 ", "#l2:3"] {
            page.line_input = line_jump_input(input);
            page.jump_to_input().unwrap();
            assert_eq!(page.line_input, "2:3");
            assert_eq!(page.selected_text(), Some("a雪🗂z"));
            assert_eq!(page.column_range(2, "a雪🗂z"), Some(4..8));
            assert_eq!(page.column_range(1, "head"), None);
            assert_eq!(
                page.reveal_text().map(|(prefix, _)| prefix).as_deref(),
                Some(" 2 │ a雪")
            );
            assert_eq!(source_status(&page, 3), "Line 2, column 3 · 3 lines");
            assert!(page.matches.active().is_none());
            assert_eq!(page.matches.hits(Some(2)).len(), 1);
        }
        page.click_line(1, true);
        assert_eq!(page.selected_text(), Some("head\r\na雪🗂z"));
        assert_eq!(page.column, None);
        page.line_input = "2:4".into();
        page.jump_to_input().unwrap();
        page.line_input = ".+1".into();
        page.jump_to_input().unwrap();
        assert_eq!(page.selected_text(), Some("tail"));
        assert_eq!(page.column, None);
    }

    #[test]
    fn line_jump_starts_find_at_the_unicode_column_then_cycles_active_hits() {
        let mut page = text_page("雪🌱foo middle foo\r\nfoo");
        page.find_query = "foo".into();
        page.find_open = true;
        page.update_matches();
        for (input, previous, expected_byte) in [
            ("1:7", false, 18),
            ("1:7", true, 7),
            ("1:4", false, 7),
            ("1:4", true, 7),
            ("1", false, 7),
            ("1", true, 18),
        ] {
            page.line_input = input.into();
            page.jump_to_input().unwrap();
            assert!(page.navigate_find(FindMove::step(previous)));
            let hit = page.matches.active().unwrap();
            assert_eq!((hit.line, hit.start), (1, expected_byte), "{input}");
            assert_eq!(page.column, None);
        }
        assert!(page.navigate_find(FindMove::Next));
        assert_eq!(page.matches.active().unwrap().line, 2);
        assert!(page.navigate_find(FindMove::Next));
        assert_eq!(page.matches.active().unwrap().start, 7);
        assert!(page.navigate_find(FindMove::Previous));
        assert_eq!(page.matches.active().unwrap().line, 2);
    }

    #[test]
    fn preview_regex_navigates_from_source_columns_and_rescans_on_reload() {
        let mut page = text_page("雪🌱R01 middle R02\r\nR03");
        page.find_open = true;
        page.edit_find(r"R\d+");
        assert!(page.matches.is_empty(), "literal by default");
        page.use_regex = true;
        page.update_matches();
        assert_eq!(page.matches.status(), "3 matches · 2 lines");
        page.line_input = "1:4".into();
        page.jump_to_input().unwrap();
        assert!(page.navigate_find(FindMove::Previous));
        assert_eq!(page.matches.active().unwrap().start, 7);
        assert!(page.navigate_find(FindMove::Next));
        assert_eq!(page.reveal_text().unwrap().1, "R02");
        assert_eq!(page.selected_text(), Some("雪🌱R01 middle R02"));
        page.finish_read(decode_preview(
            b"R5\nR6".to_vec(),
            "/tmp/sample.txt".into(),
            None,
            false,
        ));
        assert!(page.use_regex);
        assert_eq!(page.matches.status(), "2 matches");
        assert!(page.navigate_find(FindMove::Previous));
        assert_eq!(page.selected_text(), Some("R5"));
        page.edit_find("[");
        assert!(page.matches.error().is_some());
        assert!(!page.navigate_find(FindMove::Next));
        assert_eq!(page.selected_text(), Some("R5"));
    }

    #[test]
    fn copy_location_uses_the_resolved_path_and_committed_source_selection() {
        let mut page = text_page("one\n雪🌱xyz\nthree\nfour");
        assert!(page.location_text(&page.location_identity).is_none());
        page.finish_read(decode_preview(
            "one\n雪🌱xyz\nthree\nfour".as_bytes().to_vec(),
            "/tmp/库.rs".into(),
            Some((2, Some(3))),
            false,
        ));
        let location = page.location_text(&page.location_identity).unwrap();
        assert_eq!(location, "/tmp/库.rs:2:3");
        page.click_line(4, false);
        assert_eq!(
            page.location_text(&page.location_identity).as_deref(),
            Some("/tmp/库.rs:4")
        );
        page.click_line(2, true);
        let range = page.location_text(&page.location_identity).unwrap();
        assert_eq!(range, "/tmp/库.rs#L2-L4");
        assert_eq!(page.selected_text(), Some("雪🌱xyz\nthree\nfour"));

        let mut picker = crate::quick_select::QuickSelect::new();
        picker.scan(&format!("{location}\n{range}"));
        picker.filter("line:2 col:3");
        assert_eq!(picker.copy_all(), Some(location));
        picker.filter("line:3");
        assert_eq!(picker.copy_all(), Some(range));
    }

    #[test]
    fn copy_location_uses_scalar_columns_and_retires_same_line_find_requests() {
        let mut page = text_page("α🌱A\u{301}雪 雪\r\nother");
        page.line_input = "1:2".into();
        page.jump_to_input().unwrap();
        page.line_input = "2:4".into();
        assert_eq!(
            page.location_text(&page.location_identity).as_deref(),
            Some("/tmp/sample.txt:1:2")
        );
        assert_eq!(page.line_input, "2:4");
        page.set_find_open(true);
        page.edit_find("雪");
        assert!(page.navigate_find(FindMove::Next));
        let old = page.location_identity.clone();
        assert_eq!(
            page.location_text(&old).as_deref(),
            Some("/tmp/sample.txt:1:5")
        );
        assert!(page.navigate_find(FindMove::Next));
        assert!(page.location_text(&old).is_none());
        assert_eq!(
            page.location_text(&page.location_identity).as_deref(),
            Some("/tmp/sample.txt:1:7")
        );
        page.set_find_open(false);
        assert_eq!(
            page.location_text(&page.location_identity).as_deref(),
            Some("/tmp/sample.txt:1")
        );
    }

    #[test]
    fn copy_location_refuses_stale_columns_ranges_and_snapshots() {
        let mut page = text_page("abc\ndef");
        page.line_input = "1:3".into();
        page.jump_to_input().unwrap();
        let old = page.location_identity.clone();
        page.snapshot_current = false;
        assert!(page.location_text(&old).is_none());
        page.finish_read(Err("failed".into()));
        assert!(page.location_text(&page.location_identity).is_none());
        page.finish_read(decode_preview(
            b"x".to_vec(),
            "/tmp/sample.txt".into(),
            None,
            false,
        ));
        assert!(page.location_text(&page.location_identity).is_none());
        page.click_line(1, false);
        assert!(page.location_text(&old).is_none());
        page.select_lines(LineSelection {
            anchor: 2,
            extent: 1,
        });
        assert!(page.location_text(&page.location_identity).is_none());
    }

    #[test]
    fn copy_location_does_not_escape_or_lossily_rewrite_unsafe_paths() {
        use std::os::unix::ffi::OsStrExt;
        let mut page = text_page("x");
        for path in [
            Path::new("relative.txt"),
            Path::new("/tmp/unsafe\nfile"),
            Path::new("/tmp/unsafe\u{202e}file"),
            Path::new("/tmp/replacement\u{fffd}"),
            Path::new(std::ffi::OsStr::from_bytes(b"/tmp/raw\xff")),
        ] {
            page.finish_read(decode_preview(
                b"x".to_vec(),
                path.into(),
                Some((1, None)),
                false,
            ));
            assert!(page.location_text(&page.location_identity).is_none());
        }
    }

    #[test]
    fn copy_matching_lines_keeps_each_source_row_once_without_moving_the_selection() {
        let mut page = text_page("雪\tR1 R2  \r\nskip\nR3\nskip\r\nR3\r\n");
        page.set_find_open(true);
        page.use_regex = true;
        page.edit_find(r"R\d+");
        assert!(page.navigate_find(FindMove::Next));
        assert!(page.navigate_find(FindMove::Next));
        let active = page.matches.active();
        assert_eq!(page.matches.status(), "2/4 · 3 lines");
        assert_eq!(page.copyable_line_count(), Ok(3));
        assert_eq!(
            page.matching_text(&page.match_identity).as_deref(),
            Some("雪\tR1 R2  \r\nR3\nR3")
        );
        assert_eq!(page.selected_text(), Some("雪\tR1 R2  "));
        assert_eq!(page.matches.active(), active);
        page.edit_find("R1");
        assert_eq!(page.copyable_line_count(), Ok(1));
        assert_eq!(
            page.matching_text(&page.match_identity).as_deref(),
            Some("雪\tR1 R2  ")
        );
    }

    #[test]
    fn numbered_find_jump_keeps_scope_source_columns_and_following_navigation() {
        let mut page = text_page("R0\n雪 R1 R2\r\ngap\nR3 R4\nR5");
        page.set_find_open(true);
        page.edit_jump_input("#L2-L4");
        page.jump_to_input().unwrap();
        let scope = page.selection;
        page.set_find_selection(scope);
        page.use_regex = true;
        page.edit_find(r"R\d+");
        let all = page.match_identity.clone();
        for (input, suffix, expected) in [
            ("@4", "4:4", "R4"),
            ("@01", "2:3", "R1"),
            (" @2 ", "2:6", "R2"),
        ] {
            let old = page.location_identity.clone();
            page.edit_jump_input(input);
            page.jump_to_input().unwrap();
            assert_eq!(page.find_selection, scope);
            assert!(page.location_text(&old).is_none());
            assert_eq!(
                page.location_text(&page.location_identity),
                Some(format!("/tmp/sample.txt:{suffix}"))
            );
            assert_eq!(
                page.hit_text(HitCopy::Current, &page.location_identity)
                    .as_deref(),
                Some(expected)
            );
            assert_eq!(
                page.hit_text(HitCopy::All, &all).as_deref(),
                Some("R1\nR2\nR3\nR4")
            );
        }
        assert_eq!(page.jump_input(), "2");
        assert_eq!(page.matches.status(), "2/4 · 2 lines");
        assert!(page.navigate_find(FindMove::Next));
        assert_eq!(page.matches.status(), "3/4 · 2 lines");
        assert!(page.navigate_find(FindMove::Previous));
        assert_eq!(page.matches.status(), "2/4 · 2 lines");
        page.edit_jump_input("#L2");
        page.jump_to_input().unwrap();
        assert!(page.matches.active().is_none());
    }

    #[test]
    fn numbered_find_rejects_invalid_ordinals_and_retires_stale_drafts() {
        let mut page = text_page("hi hi\nother");
        page.edit_jump_input("@1");
        assert!(page.jump_to_input().is_err());
        page.set_find_open(true);
        page.edit_jump_input("@1");
        assert!(page.jump_to_input().is_err());
        page.edit_find("hi");
        assert!(page.navigate_find(FindMove::Last));
        let old = page.location_identity.clone();
        page.edit_jump_input("2:4");
        for input in [
            "@",
            "@0",
            "@-1",
            "@+2",
            "@ 1",
            "@3",
            "@1:1",
            "@1-2",
            "@１",
            "@2\u{202e}",
            "@1\n2",
            "@18446744073709551616",
            "@000000000000000000000000000000019",
        ] {
            page.edit_jump_input(input);
            assert!(page.jump_to_input().is_err(), "{input}");
            assert_eq!(
                page.location_text(&old).as_deref(),
                Some("/tmp/sample.txt:1:4")
            );
        }
        assert!(page.cancel_number());
        assert_eq!(page.jump_input(), "2:4");
        page.edit_jump_input("@1");
        page.edit_find("other");
        assert_eq!(page.jump_input(), "2:4");
        assert!(!page.cancel_number());
        page.edit_jump_input("@1");
        page.finish_read(Err("file missing".into()));
        assert_eq!(page.jump_input(), "2:4");
        page.edit_jump_input("@1");
        assert!(page.jump_to_input().is_err());
        page.finish_read(decode_preview(
            b"other\nother".to_vec(),
            "/tmp/sample.txt".into(),
            None,
            false,
        ));
        assert_eq!(page.jump_input(), "2:4");
        page.edit_jump_input("@1");
        page.set_find_open(false);
        assert_eq!(page.jump_input(), "2:4");
    }

    #[test]
    fn numbered_find_allows_only_indexed_matches_of_a_partial_scan() {
        let mut page = text_page(&"x".repeat(65536));
        page.set_find_open(true);
        page.edit_find("x");
        assert!(page.matches.copyable_hits().is_err());
        page.edit_jump_input("@4096");
        page.jump_to_input().unwrap();
        page.edit_jump_input("@4097");
        assert!(page.jump_to_input().is_err());
        assert_eq!(page.matches.active().unwrap().start, 4095);
        assert!(page.navigate_find(FindMove::Next));
        assert_eq!(page.matches.active().unwrap().start, 0);
    }

    #[test]
    fn preview_line_navigation_retains_frozen_rows_and_absolute_locations() {
        let mut page = text_page("R0\n雪 R1 R2\r\ngap\nR3 R4\nR5");
        page.set_find_open(true);
        page.line_input = "2-4".into();
        page.jump_to_input().unwrap();
        let scope = page.selection;
        page.set_find_selection(scope);
        page.use_regex = true;
        page.edit_find(r"R\d+");
        let batch = page.match_identity.clone();
        for (movement, suffix) in [
            (FindMove::NextRow, "2:3"),
            (FindMove::Next, "2:6"),
            (FindMove::NextRow, "4:1"),
            (FindMove::Last, "4:4"),
            (FindMove::PreviousRow, "2:3"),
            (FindMove::PreviousRow, "4:1"),
            (FindMove::First, "2:3"),
        ] {
            let old = page.location_identity.clone();
            assert!(page.navigate_find(movement));
            assert!(page.location_text(&old).is_none());
            assert_eq!(
                page.location_text(&page.location_identity),
                Some(format!("/tmp/sample.txt:{suffix}"))
            );
            assert_eq!(page.find_selection, scope);
            assert_eq!(
                page.matching_text(&batch).as_deref(),
                Some("雪 R1 R2\r\nR3 R4")
            );
        }
        page.finish_read(decode_preview(
            b"R0\ngap\nR9\nR6 R7\nR5".to_vec(),
            "/tmp/sample.txt".into(),
            None,
            false,
        ));
        assert!(page.matching_text(&batch).is_none());
        assert!(page.navigate_find(FindMove::NextRow));
        assert_eq!(page.matches.active().unwrap().line, 3);
        assert_eq!(page.matches.status(), "1/3 · 2 lines");
    }

    #[test]
    fn find_selection_freezes_reversed_rows_for_navigation_and_copy() {
        let mut page = text_page("R0\n雪 R1 R2\r\nignore\nR3\r\nR4");
        page.set_find_open(true);
        page.edit_find("R");
        let all = page.match_identity.clone();
        page.click_line(4, false);
        page.click_line(2, true);
        let range = page.selection;
        page.set_find_selection(range);
        assert!(page.matching_text(&all).is_none());
        assert_eq!(page.matches.status(), "3 matches · 2 lines");
        assert_eq!(page.copyable_line_count(), Ok(2));
        let scoped = page.match_identity.clone();
        for (previous, suffix) in [
            (false, "2:3"),
            (false, "2:6"),
            (false, "4:1"),
            (false, "2:3"),
            (true, "4:1"),
        ] {
            assert!(page.navigate_find(FindMove::step(previous)));
            assert_eq!(
                page.location_text(&page.location_identity),
                Some(format!("/tmp/sample.txt:{suffix}"))
            );
            assert_eq!(page.find_selection, range);
            assert_eq!(
                page.matching_text(&scoped).as_deref(),
                Some("雪 R1 R2\r\nR3")
            );
        }
        page.line_input = "5".into();
        page.jump_to_input().unwrap();
        page.use_regex = true;
        page.edit_find(r"R\d+");
        assert!(page.matching_text(&scoped).is_none());
        assert!(page.navigate_find(FindMove::Next));
        assert_eq!(page.matches.active().unwrap().line, 2);
        page.set_find_selection(None);
        assert_eq!(page.matches.status(), "5 matches · 4 lines");
        assert!(page.find_selection.is_none());
    }

    #[test]
    fn find_selection_excludes_unselected_rows_before_spending_search_budgets() {
        let mut page = text_page(&format!("{}\nx雪 x\nx\u{fffd}", "x".repeat(32 * 1024)));
        page.set_find_open(true);
        page.click_line(2, false);
        let chosen = page.selection;
        for regex in [false, true] {
            page.use_regex = regex;
            page.edit_find("x");
            assert!(page.copyable_line_count().is_err());
            page.set_find_selection(chosen);
            assert_eq!(page.matches.status(), "2 matches · 1 line");
            assert_eq!(page.matches.hits(Some(2)).len(), 2);
            assert_eq!(
                page.matching_text(&page.match_identity).as_deref(),
                Some("x雪 x")
            );
            page.set_find_open(false);
            assert!(page.find_selection.is_none());
            page.set_find_open(true);
            assert!(page.copyable_line_count().is_err());
        }
        // A queued action for a different selection cannot enable a scope.
        page.click_line(3, false);
        page.set_find_selection(chosen);
        assert!(page.find_selection.is_none());
    }

    #[test]
    fn find_selection_rechecks_both_endpoints_and_preserves_absolute_hits_on_reload() {
        let mut page = text_page("hit\nhit\nhit\nhit");
        page.set_find_open(true);
        page.line_input = "2-3".into();
        page.jump_to_input().unwrap();
        page.set_find_selection(page.selection);
        page.edit_find("hit");
        assert!(page.navigate_find(FindMove::Next));
        assert!(page.navigate_find(FindMove::Next));
        let old = page.match_identity.clone();
        let reload = |page: &mut Page, data: &str| {
            page.finish_read(decode_preview(
                data.as_bytes().to_vec(),
                "/tmp/sample.txt".into(),
                None,
                false,
            ));
        };
        reload(&mut page, "hit long prefix\nhit again\nhit\nhit");
        assert_eq!(page.matches.active().unwrap().line, 3);
        assert!(page.matching_text(&old).is_none());
        assert_eq!(
            page.matching_text(&page.match_identity).as_deref(),
            Some("hit again\nhit")
        );
        reload(&mut page, "hit\nhit");
        assert!(page.matches.error().is_some());
        assert!(!page.navigate_find(FindMove::Previous));
        assert!(page.matching_text(&page.match_identity).is_none());
        page.click_line(1, false);
        page.edit_find("h");
        assert!(page.matches.is_empty());
        reload(&mut page, "hit\nrow two\nhit");
        assert_eq!(page.matches.matching_lines().collect::<Vec<_>>(), [3]);
        reload(&mut page, "hit");
        page.set_find_selection(None);
        assert!(page.matches.error().is_none());
        assert_eq!(page.copyable_line_count(), Ok(1));
    }

    #[test]
    fn copy_hits_preserves_source_order_duplicates_case_and_selection() {
        let mut page = text_page("k0\r\n雪K1 k2\r\nk2\nK3");
        page.set_find_open(true);
        page.use_regex = true;
        page.match_case = false;
        page.edit_find("k[0-9]");
        let all = page.match_identity.clone();
        assert_eq!(
            page.hit_text(HitCopy::All, &all).as_deref(),
            Some("k0\nK1\nk2\nk2\nK3")
        );
        assert!(page
            .hit_text(HitCopy::Current, &page.location_identity)
            .is_none());
        page.line_input = "2-3".into();
        page.jump_to_input().unwrap();
        page.set_find_selection(page.selection);
        assert!(page.hit_text(HitCopy::All, &all).is_none());
        let scoped = page.match_identity.clone();
        assert!(page.navigate_find(FindMove::First));
        let first = page.location_identity.clone();
        assert_eq!(
            page.hit_text(HitCopy::Current, &first).as_deref(),
            Some("K1")
        );
        assert!(page.navigate_find(FindMove::Next));
        assert!(page.hit_text(HitCopy::Current, &first).is_none());
        let selected = page.location_identity.clone();
        assert_eq!(
            page.hit_text(HitCopy::Current, &selected).as_deref(),
            Some("k2")
        );
        assert_eq!(
            page.hit_text(HitCopy::All, &scoped).as_deref(),
            Some("K1\nk2\nk2")
        );
        assert_eq!(
            page.location_text(&selected).as_deref(),
            Some("/tmp/sample.txt:2:5")
        );
        page.finish_read(Err("failed".into()));
        assert!(page.hit_text(HitCopy::Current, &selected).is_none());
        assert!(page.hit_text(HitCopy::All, &page.match_identity).is_none());
    }

    #[test]
    fn hit_export_rejects_unsafe_text_and_partial_batches_but_allows_safe_active_hits() {
        let mut page = text_page("safe\tword\r\nunsafe\u{fffd}word");
        page.set_find_open(true);
        page.use_regex = true;
        page.edit_find("word");
        assert!(page.matching_text(&page.match_identity).is_none());
        assert_eq!(
            page.hit_text(HitCopy::All, &page.match_identity).as_deref(),
            Some("word\nword")
        );
        page.edit_find(".+");
        assert!(page.hit_text(HitCopy::All, &page.match_identity).is_none());
        assert!(page.navigate_find(FindMove::Last));
        assert!(page
            .hit_text(HitCopy::Current, &page.location_identity)
            .is_none());
        assert!(page.navigate_find(FindMove::First));
        assert_eq!(
            page.hit_text(HitCopy::Current, &page.location_identity)
                .as_deref(),
            Some("safe\tword")
        );
        for query in ["", "^", "["] {
            page.edit_find(query);
            assert!(page.hit_text(HitCopy::All, &page.match_identity).is_none());
        }
        let mut page = text_page(&"x".repeat(65536));
        page.set_find_open(true);
        for regex in [false, true] {
            page.use_regex = regex;
            page.edit_find("x");
            assert!(page.hit_text(HitCopy::All, &page.match_identity).is_none());
            assert!(page.navigate_find(FindMove::First));
            assert_eq!(
                page.hit_text(HitCopy::Current, &page.location_identity)
                    .as_deref(),
                Some("x")
            );
        }
        let old = page.location_identity.clone();
        page.set_find_open(false);
        page.set_find_open(true);
        assert!(page.hit_text(HitCopy::Current, &old).is_none());
    }

    #[test]
    fn copy_matching_lines_rejects_held_requests_and_stale_snapshots() {
        let mut page = text_page("foo\nbar");
        page.set_find_open(true);
        page.edit_find("foo");
        let old = page.match_identity.clone();
        page.edit_find("bar");
        page.edit_find("foo");
        assert!(page.matching_text(&old).is_none());
        let old = page.match_identity.clone();
        page.set_find_open(false);
        assert!(page.matching_text(&old).is_none());
        page.set_find_open(true);
        assert!(page.matching_text(&old).is_none());
        let old = page.match_identity.clone();
        page.snapshot_current = false;
        assert!(page.matching_text(&old).is_none());
        page.finish_read(Err("unavailable".into()));
        page.edit_find("foo");
        assert_eq!(page.matches.status(), "1 match");
        assert!(page.matching_text(&page.match_identity).is_none());
        let failed = page.match_identity.clone();
        page.finish_read(decode_preview(
            b"new foo".to_vec(),
            "/tmp/sample.txt".into(),
            None,
            false,
        ));
        assert!(page.matching_text(&failed).is_none());
        assert_eq!(
            page.matching_text(&page.match_identity).as_deref(),
            Some("new foo")
        );
    }

    #[test]
    fn copy_matching_lines_requires_complete_safe_results() {
        let mut page = text_page("good hit\nhit\u{fffd}\nhit\rhidden\n");
        page.set_find_open(true);
        for query in ["", "absent", "hit", "hidden", "["] {
            page.use_regex = query == "[";
            page.edit_find(query);
            assert!(
                page.matching_text(&page.match_identity).is_none(),
                "{query}"
            );
        }
        page.edit_find("^good");
        assert_eq!(
            page.matching_text(&page.match_identity).as_deref(),
            Some("good hit")
        );
        let mut page = text_page(&"x".repeat(64 * 1024));
        page.set_find_open(true);
        page.edit_find("x");
        assert!(!page.matches.is_empty());
        assert!(page.matching_text(&page.match_identity).is_none());
        page.use_regex = true;
        page.update_matches();
        assert!(page.matches.status().starts_with("Partial scan"));
        assert!(page.matching_text(&page.match_identity).is_none());
    }

    #[test]
    fn preview_find_never_searches_a_truncated_or_sanitized_expression() {
        let exact = "雪".repeat(QUERY_LIMIT);
        let mut page = text_page(&exact);
        page.use_regex = true;
        page.edit_find(&exact);
        assert_eq!(page.matches.status(), "1 match");
        page.edit_find(&format!("{exact}x"));
        assert!(page.find_query.ends_with('…'));
        assert!(page.matches.is_empty());
        page.use_regex = false;
        page.update_matches();
        assert!(page.matches.error().is_some());
        assert!(!page.navigate_find(FindMove::Previous));
        for bad in ["雪\n雪", "雪\u{fffd}雪", "雪\u{202e}雪"] {
            page.edit_find(bad);
            assert_eq!(page.find_query, "雪\u{fffd}雪");
            assert!(page.matches.error().is_some());
            assert!(!page.navigate_find(FindMove::Next));
        }
        page.edit_find("雪");
        assert!(page.matches.error().is_none());
        assert!(page.navigate_find(FindMove::Next));
    }

    #[test]
    fn line_jump_find_uses_reported_columns_and_falls_back_to_the_whole_line() {
        let mut page = text_page("foo middle foo\nfoo");
        page.find_query = "foo".into();
        page.update_matches();
        for (column, previous, expected_byte) in [
            (6, false, 11),
            (6, true, 0),
            (usize::MAX, false, 0),
            (usize::MAX, true, 11),
        ] {
            page.matches.clear_active();
            page.select_line(1);
            page.column = Some(SelectedColumn::Reported(column));
            assert!(page.navigate_find(FindMove::step(previous)));
            assert_eq!(page.matches.active().unwrap().start, expected_byte);
        }
    }

    #[test]
    fn line_jump_to_invalid_column_keeps_selection_and_active_match() {
        let mut page = text_page("a雪\r\n\r\nother\n");
        page.find_open = true;
        page.find_query = "other".into();
        page.update_matches();
        let hit = page.matches.navigate(FindMove::Next, None).unwrap();
        page.select_line(hit.line);
        let clipped = format!("1:{:031}2", 0);
        let overflow = format!("1:{}0", usize::MAX);
        for input in [
            "0:1",
            "1:0",
            "1:3",
            "2:1",
            "4:1",
            "5:1",
            ":",
            "1:",
            ":2",
            "1:1:2",
            "1-1:1",
            "#L1-L3:2",
            ".-2:1",
            "$:1",
            "+1:1",
            "1:+1",
            "1: 1",
            "1:１",
            "1:1\n",
            "1:1\u{202e}",
            &clipped,
            &overflow,
        ] {
            page.line_input = line_jump_input(input);
            assert!(page.jump_to_input().is_err(), "{input}");
            assert_eq!(page.selected_text(), Some("other"));
            assert_eq!(page.matches.active(), Some(hit));
        }
    }

    #[test]
    fn line_jump_rechecks_entered_column_after_reload() {
        let mut page = text_page("head\na雪🗂z");
        page.line_input = "2:3".into();
        page.jump_to_input().unwrap();
        for source in ["head\n雪", "head\n雪a🗂"] {
            page.finish_read(decode_preview(
                source.as_bytes().to_vec(),
                "/tmp/sample.txt".into(),
                None,
                false,
            ));
            assert_eq!(page.line_input, "2:3");
            if source.ends_with('雪') {
                assert!(page.reveal_text().is_none());
                assert!(source_status(&page, 2).contains("no longer has column 3"));
            } else {
                assert_eq!(
                    page.reveal_text().map(|(prefix, _)| prefix).as_deref(),
                    Some(" 2 │ 雪a")
                );
                assert_eq!(source_status(&page, 2), "Line 2, column 3 · 2 lines");
            }
        }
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

    #[test]
    fn reloading_a_link_preserves_the_chosen_range_or_refuses_a_partial_copy() {
        let dir = Fixture::new();
        let path = dir.0.join("linked.txt");
        let location = SourceLocation {
            line: 1,
            column: Some(2),
        };
        let target = ReadTarget::reference("linked.txt", &dir.0, Some(location)).unwrap();
        let mut page = Page::new(1, 2, target, false, 600.0);
        let reload = |page: &mut Page| page.finish_read(page.target.clone().load());
        // A failed first read must not consume the link before a retry.
        assert!(!reload(&mut page));
        std::fs::write(&path, "one\ntwo\nthree").unwrap();
        assert!(reload(&mut page));
        assert_eq!(page.column, Some(SelectedColumn::Reported(2)));
        assert!(source_status(&page, 3).contains("(reported)"));
        assert_eq!(page.selected_text(), Some("one"));
        let selection = LineSelection {
            anchor: 2,
            extent: 3,
        };
        page.select_lines(selection);
        std::fs::remove_file(&path).unwrap();
        assert!(!reload(&mut page));
        assert_eq!(page.selected_text(), Some("two\nthree"));
        std::fs::write(&path, "one\nchanged\nthree").unwrap();
        assert!(!reload(&mut page));
        assert_eq!(page.selection, Some(selection));
        assert_eq!(page.column, None);
        assert_eq!(page.selected_text(), Some("changed\nthree"));
        std::fs::write(&path, "one\nchanged").unwrap();
        assert!(!reload(&mut page));
        assert_eq!(page.selected_text(), None);
        page.select_line(2);
        assert_eq!(page.selected_text(), Some("changed"));
    }

    #[test]
    fn comic_image_dismisses_find_but_keeps_the_query_for_the_index() {
        let path = Path::new("/tmp/story.cbz");
        let target = ReadTarget::codex_document(path).unwrap();
        let mut page = Page::new(1, 2, target, false, 600.);
        let snapshot = |index, content| {
            Ok(Preview::new(
                path.into(),
                content,
                None,
                Some(DocumentPage {
                    label: "CBZ".into(),
                    index,
                    pages: 2,
                }),
            ))
        };
        let listing = || snapshot(1, Content::Text("page1.png".into()));
        page.finish_read(listing());
        page.set_find_open(true);
        page.edit_find("page");
        page.finish_read(Err("unreadable".into()));
        assert!(page.find_open);
        page.finish_read(listing());
        assert!(page.find_open);

        page.finish_read(snapshot(
            0,
            Content::Image {
                handle: iced::widget::image::Handle::from_rgba(1, 1, vec![255; 4]),
                width: 1,
                height: 1,
            },
        ));
        assert!(!page.find_open);
        assert!(page.matches.is_empty());
        page.finish_read(listing());
        assert!(!page.find_open);
        assert_eq!(page.find_query, "page");
        assert!(!page.matches.is_empty());
    }

    #[test]
    fn codex_documents_turn_pages_only_on_success_and_keep_the_original_path() {
        let path = Path::new("/tmp/报告.xlsx");
        let target = ReadTarget::codex_document(path).unwrap();
        let mut page = Page::new(4, 7, target, false, 600.0);
        let sheet = |index| {
            Ok(Preview::new(
                path.to_owned(),
                Content::Text(format!("Sheet {index}\nitem,price")),
                None,
                Some(DocumentPage {
                    label: "Workbook".into(),
                    index,
                    pages: 2,
                }),
            ))
        };
        assert_eq!(page.default_app_path(), None);
        page.finish_read(sheet(0));
        assert!(!page.can_turn_to(0));
        assert!(page.can_turn_to(1));
        assert!(!page.can_turn_to(2));
        page.select_line(2);
        assert_eq!(page.selected_text(), Some("item,price"));
        assert!(matches!(
            page.location_target(),
            Some(LocationTarget::Document(1, Some(lines))) if lines == LineSelection::single(2)
        ));
        assert_eq!(
            page.location_text(&page.location_identity).as_deref(),
            Some("1:2"),
            "extracted sheets have page coordinates, never file paths"
        );
        page.scroll_y = 300.;
        page.finish_read(Err("broken sheet".into()));
        assert_eq!(page.target.document_page, Some(0));
        assert_eq!(page.selected_text(), Some("item,price"));
        page.finish_read(sheet(1));
        assert_eq!(page.target.document_page, Some(1));
        assert_eq!(page.selection, None);
        assert_eq!(page.scroll_y, 0.);
        assert!(page.can_turn_to(0));
        assert!(!page.can_turn_to(1));
        assert_eq!(page.default_app_path().as_deref(), Some(path));
    }

    #[test]
    fn only_explicit_codex_requests_offer_the_desktop_action() {
        let root = Path::new("/work");
        let target =
            ReadTarget::codex_reference("report.pdf", root, iced::widget::Id::unique()).unwrap();
        assert_eq!(target.document_page, Some(0));
        let mut page = Page::new(4, 7, target, true, 600.0);
        assert!(page.default_app_path().is_none());
        page.phase = Phase::Reading;
        assert!(page.default_app_path().is_none());
        page.finish_read(Err("PDF decoder unavailable".into()));
        assert_eq!(page.default_app_path(), Some(root.join("report.pdf")));
        let plain = text_page("ordinary terminal output");
        assert!(plain.default_app_path().is_none());
        assert!(ReadTarget::codex_document(Path::new("relative.png")).is_err());
        assert!(ReadTarget::codex_document(Path::new("/work/../image.png")).is_err());
        let target =
            ReadTarget::codex_reference("report.json:42", root, iced::widget::Id::unique())
                .unwrap();
        assert_eq!(target.document_page, None);
        let mut ambiguous = Page::new(4, 8, target, true, 600.0);
        ambiguous.finish_read(Err("unknown file".into()));
        assert!(ambiguous.default_app_path().is_none());
    }

    #[test]
    fn cli_source_retains_search_and_syntax_and_rejects_redirected_reloads() {
        let dir = Fixture::new();
        let path = dir.0.join("test.rs");
        std::fs::write(&path, "fn run() {}\n").unwrap();
        let target = ReadTarget::codex_document(&path).unwrap();
        let preview = target.clone().load().unwrap();
        assert_eq!(preview.language(), Language::Rust);
        let mut page = Page::new(4, 7, target.clone(), false, 600.0);
        page.finish_read(Ok(preview));
        page.select_line(1);
        assert!(page.location_target().is_some());
        page.edit_find("run");
        assert!(!page.matches.is_empty());
        std::fs::rename(&path, dir.0.join("old.rs")).unwrap();
        symlink(dir.0.join("old.rs"), &path).unwrap();
        assert!(target.load().is_err());
    }

    #[test]
    fn codex_reference_rechecks_project_and_ancestors_on_exact_and_fallback_reads() {
        let f = Fixture::new();
        let root = f.0.join("parent/project");
        let other = f.0.join("alternate/project");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        for dir in [&root, &other] {
            std::fs::write(dir.join("app.rs"), "first\nsecond").unwrap();
        }
        let scoped = |name| ReadTarget::codex_reference(name, &root, iced::widget::Id::unique());
        let direct = scoped("app.rs").unwrap();
        let line = scoped("app.rs:2:1").unwrap();
        assert_eq!(direct.clone().load().unwrap().path, root.join("app.rs"));
        assert_eq!(line.clone().load().unwrap().location, Some((2, Some(1))));
        assert!(scoped(".git/config").is_err());
        assert!(scoped("ma\u{fff9}in.rs").is_err());
        std::fs::rename(&root, f.0.join("old")).unwrap();
        symlink(&other, &root).unwrap();
        assert!(direct.clone().load().is_err());
        assert!(line.clone().load().is_err());
        std::fs::remove_file(&root).unwrap();
        std::fs::remove_dir(f.0.join("parent")).unwrap();
        symlink(f.0.join("alternate"), f.0.join("parent")).unwrap();
        assert!(direct.load().is_err());
        assert!(line.load().is_err());
    }

    #[test]
    fn codex_workspace_image_rejects_escapes_aliases_and_wrong_headers() {
        let f = Fixture::new();
        let other = Fixture::new();
        let path = f.0.join("image.png");
        image::RgbImage::new(1, 1).save(&path).unwrap();
        let checked = WorkspaceImage::check(&f.0, "image.png").unwrap();
        assert!(WorkspaceImage::check(&f.0, path.to_str().unwrap()).unwrap() == checked);
        assert!(WorkspaceImage::check(&other.0, path.to_str().unwrap()).is_err());
        symlink(&path, f.0.join("alias.png")).unwrap();
        symlink(&f.0, f.0.join("alias")).unwrap();
        std::fs::create_dir(f.0.join(".git")).unwrap();
        std::fs::copy(&path, f.0.join(".git/image.png")).unwrap();
        std::fs::copy(&path, f.0.join("fake.jpg")).unwrap();
        std::fs::write(f.0.join("header.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        for name in [
            "image.png ",
            " image.png",
            "image.png/",
            "header.png",
            "alias.png",
            "alias/image.png",
            "./.git/image.png",
            "a/../image.png",
            "../image.png",
            "fake.jpg",
            "https://example.org/image.png",
        ] {
            assert!(WorkspaceImage::check(&f.0, name).is_err(), "{name}");
        }
        image::RgbImage::new(4, 4).save(&path).unwrap();
        assert!(WorkspaceImage::check(&f.0, "image.png").unwrap() != checked);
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
    fn document_shortcuts_respect_existing_bindings_and_one_based_input() {
        use crate::keybindings::KeyBindings;
        use keyboard::{
            key::{Code, Named, Physical},
            Event, Key, Location, Modifiers,
        };
        let event = |key: Key, modifiers| Event::KeyPressed {
            modified_key: key.clone(),
            key,
            physical_key: Physical::Code(Code::Home),
            location: Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        };
        let mut bindings = KeyBindings::default_bindings();
        let path = Path::new("/tmp/report.pdf");
        let mut page = Page::new(1, 2, ReadTarget::codex_document(path).unwrap(), false, 600.);
        let open = event(Key::Character("o".into()), Modifiers::CTRL);
        let reload = event(Key::Character("r".into()), Modifiers::CTRL);
        let jump = event(Key::Character("j".into()), Modifiers::CTRL);
        assert!(page.document_shortcut(&bindings, &jump).is_none());
        assert!(page.document_shortcut(&bindings, &open).is_none());
        assert!(text_page("unrelated")
            .document_shortcut(&bindings, &open)
            .is_none());
        page.finish_read(Err("decoder missing".into()));
        assert!(matches!(
            page.document_shortcut(&bindings, &open),
            Some(Action::OpenDefault)
        ));
        assert!(matches!(
            page.document_shortcut(&bindings, &reload),
            Some(Action::Reload)
        ));
        page.finish_read(Ok(Preview::new(
            path.into(),
            Content::Text("third".into()),
            None,
            Some(DocumentPage {
                label: "Test".into(),
                index: 2,
                pages: 5,
            }),
        )));
        for (key, modifiers, chord, expected) in [
            (Named::PageUp, Modifiers::NONE, "pageup", 1),
            (Named::PageDown, Modifiers::NONE, "pagedown", 3),
            (Named::PageUp, Modifiers::ALT, "alt+pageup", 1),
            (Named::PageDown, Modifiers::ALT, "alt+pagedown", 3),
            (Named::Home, Modifiers::ALT, "alt+home", 0),
            (Named::End, Modifiers::ALT, "alt+end", 4),
        ] {
            let press = event(Key::Named(key), modifiers);
            assert!(
                matches!(page.document_shortcut(&bindings, &press), Some(Action::DocumentPage(step)) if page.step_target(step) == Some(PageDestination::new(expected)))
            );
            bindings
                .bindings
                .insert(chord.into(), "pane:focus_left".into());
            assert!(page.document_shortcut(&bindings, &press).is_none());
        }
        let mut mark = event(Key::Character("m".into()), Modifiers::ALT);
        assert!(matches!(
            page.document_shortcut(&bindings, &mark),
            Some(Action::TogglePageMark)
        ));
        if let Event::KeyPressed { repeat, .. } = &mut mark {
            *repeat = true;
        }
        assert!(page.document_shortcut(&bindings, &mark).is_none());
        bindings
            .bindings
            .insert("alt+m".into(), "pane:focus_left".into());
        let mark = event(Key::Character("M".into()), Modifiers::ALT);
        assert!(page.document_shortcut(&bindings, &mark).is_none());
        assert!(matches!(
            page.document_input_shortcut(&bindings, &mark),
            Some(Action::WorkspaceNavigation(
                crate::keybindings::Command::PaneFocusLeft
            ))
        ));
        for (key, chord, step) in [
            (Named::PageUp, "shift+alt+pageup", PageStep::PreviousMark),
            (Named::PageDown, "shift+alt+pagedown", PageStep::NextMark),
        ] {
            let press = event(Key::Named(key), Modifiers::ALT | Modifiers::SHIFT);
            assert!(matches!(page.document_shortcut(&bindings, &press),
                Some(Action::DocumentPage(actual)) if actual == step));
            bindings
                .bindings
                .insert(chord.into(), "pane:focus_left".into());
            assert!(page.document_shortcut(&bindings, &press).is_none());
        }
        for (key, chord, step) in [
            (Named::ArrowLeft, "alt+left", PageStep::Back),
            (Named::ArrowRight, "alt+right", PageStep::Forward),
        ] {
            let press = event(Key::Named(key), Modifiers::ALT);
            assert!(matches!(
                page.document_shortcut(&bindings, &press),
                Some(Action::DocumentPage(actual)) if actual == step
            ));
            bindings
                .bindings
                .insert(chord.into(), "pane:focus_left".into());
            assert!(page.document_shortcut(&bindings, &press).is_none());
        }
        assert_eq!(page.current_page_number(), Some(3));
        assert!(matches!(
            page.document_shortcut(&bindings, &jump),
            Some(Action::FocusPageNumber)
        ));
        let shifted = event(
            Key::Character("J".into()),
            Modifiers::CTRL | Modifiers::SHIFT,
        );
        assert!(page.document_shortcut(&bindings, &shifted).is_none());
        let copy = event(Key::Character("Y".into()), Modifiers::CTRL | Modifiers::ALT);
        assert!(matches!(
            page.document_input_shortcut(&bindings, &copy),
            Some(Action::CopyLocation(id)) if Arc::ptr_eq(&id, &page.location_identity)
        ));
        assert!(text_page("single")
            .document_shortcut(&bindings, &copy)
            .is_none());
        bindings
            .bindings
            .insert("ctrl+alt+y".into(), "pane:focus_left".into());
        assert!(page.document_shortcut(&bindings, &copy).is_none());
        assert!(matches!(
            page.document_input_shortcut(&bindings, &copy),
            Some(Action::WorkspaceNavigation(
                crate::keybindings::Command::PaneFocusLeft
            ))
        ));
        for (chord, press) in [("ctrl+r", reload), ("ctrl+o", open), ("ctrl+j", jump)] {
            bindings
                .bindings
                .insert(chord.into(), "pane:focus_left".into());
            assert!(page.document_shortcut(&bindings, &press).is_none());
        }
        for (input, index) in [("", None), ("1", Some(0)), ("3", None), ("5", Some(4))] {
            page.page_input = input.into();
            assert_eq!(page.page_number(), Ok(index.map(PageDestination::new)));
        }
        for input in ["0", "6", "-1", "99999"] {
            page.page_input = input.into();
            assert!(page.page_number().is_err());
        }
        assert_eq!(page.target.document_page, Some(2));
    }

    #[test]
    fn page_jumps_support_relative_steps_percentages_and_full_width_input() {
        for (draft, wanted) in [
            ("１", 1),
            ("00009", 9),
            ("＄", 9),
            ("．＋２", 7),
            (".-4", 1),
            ("０％", 1),
            ("1%", 1),
            ("50%", 5),
            ("90%", 9),
            ("100％", 9),
        ] {
            assert_eq!(
                page_jump_target(&page_jump_input(draft), 5, 9),
                Some(wanted),
                "{draft}"
            );
        }
        assert_eq!(page_jump_target("50%", 1, 8), Some(4));
        assert_eq!(page_jump_target("1%", 1, 10000), Some(100));
        assert_eq!(page_jump_target(".+9999", 1, 10000), Some(10000));
        for draft in [
            "",
            "0",
            "000001",
            "10",
            ".+",
            ".-",
            ".-0",
            ".+0",
            ".-5",
            ".+5",
            "+1",
            "-1",
            "50%%",
            "101%",
            "2.5%",
            "2\n3",
            "2\u{202e}",
            "2\0",
            "3junk",
            &format!("2{}8", " ".repeat(128)),
        ] {
            assert_eq!(
                page_jump_target(page_jump_input(draft).trim(), 5, 9),
                None,
                "{draft:?}"
            );
        }
    }

    #[test]
    fn same_frame_page_controls_survive_a_new_read_but_expire_with_the_view() {
        let path = Path::new("/tmp/report.pdf");
        let target = ReadTarget::codex_document(path).unwrap();
        let mut page = Page::new(1, 2, target.clone(), false, 600.);
        page.token = 3;
        page.finish_read(Ok(Preview::new(
            path.into(),
            Content::Text("first".into()),
            None,
            Some(DocumentPage {
                label: "PDF".into(),
                index: 0,
                pages: 5,
            }),
        )));
        let next = Action::DocumentPage(PageStep::Next);
        let batch = [
            next.clone(),
            next,
            Action::FocusDocumentInput,
            Action::FocusPageNumber,
            Action::EditDocumentPage("4".into()),
            Action::JumpDocumentPage,
            Action::TogglePageMark,
            Action::ChoosePageMark(0),
            Action::OpenDefault,
            Action::Reload,
            Action::CopyText,
        ]
        .map(|action| (page.action_token(&action), action));
        let replacement = Page::new(1, 5, target, false, 600.);
        for (token, action) in batch {
            assert_ne!(token, replacement.action_token(&action));
            if matches!(
                action,
                Action::OpenDefault
                    | Action::Reload
                    | Action::CopyText
                    | Action::TogglePageMark
                    | Action::ChoosePageMark(_)
            ) {
                assert_ne!(token, page.action_token(&action));
                continue;
            }
            assert_eq!(token, page.action_token(&action));
            if let Action::DocumentPage(step) = action {
                let index = page.step_target(step).unwrap();
                if let Some(index) = page.request_page(index) {
                    page.token = 4;
                    page.begin_read(Some(index));
                }
            }
        }
        assert_eq!(page.current_page_number(), Some(3));
    }

    fn trail_page(index: usize, pages: usize) -> Preview {
        Preview::new(
            "/tmp/trail.txt".into(),
            Content::Text(format!("page {index}")),
            None,
            Some(DocumentPage {
                label: "Source · paged".into(),
                index,
                pages,
            }),
        )
    }

    fn trail_reader(pages: usize) -> Page {
        let target = ReadTarget::codex_document(Path::new("/tmp/trail.txt")).unwrap();
        let mut reader = Page::new(1, 2, target, false, 600.);
        reader.finish_read(Ok(trail_page(0, pages)));
        reader
    }

    fn visit_step(reader: &mut Page, step: PageStep) {
        let destination = reader.step_target(step).unwrap();
        let pages = reader.navigation().unwrap().1;
        let read = reader.request_page(destination);
        assert_eq!(read, Some(destination));
        reader.begin_read(read);
        let result = Ok(trail_page(destination.index, pages));
        assert_eq!(reader.take_queued_page(&result), None);
        reader.finish_read(result);
    }

    fn address_page(index: usize, pages: usize, text: &str) -> Preview {
        let sample = trail_page(index, pages);
        Preview::new(
            sample.path,
            Content::Text(text.to_owned()),
            None,
            sample.document,
        )
    }

    fn address(page: &mut Page, input: &str) -> PageDestination {
        page.page_input = page_jump_input(input);
        page.page_number().unwrap().unwrap()
    }

    #[test]
    fn copied_positions_round_trip_through_the_page_field_without_paths_or_drafts() {
        let mut page = trail_reader(5);
        page.finish_read(Ok(address_page(2, 5, "first\r\na雪🌱雪\r\nlast")));
        let copy = |p: &Page| p.location_text(&p.location_identity).unwrap();
        page.page_input = "5:15".into();
        assert_eq!(copy(&page), "3");
        page.click_line(3, false);
        assert_eq!(copy(&page), "3:3");
        page.click_line(2, true);
        let range = copy(&page);
        assert_eq!(range, "3:2-3");
        assert_eq!(page.page_input, "5:15");
        let target = address(&mut page, &range);
        assert_eq!(target.index, 2);
        let PageRoute::Source(jump) = target.route else {
            panic!()
        };
        assert!(page.jump_on_visible_page(jump));
        assert_eq!(page.selected_text(), Some("a雪🌱雪\r\nlast"));

        page.set_find_open(true);
        page.edit_find("雪");
        assert!(page.navigate_find(FindMove::First));
        let first = page.location_identity.clone();
        assert_eq!(copy(&page), "3:2:2");
        assert!(page.navigate_find(FindMove::Next));
        assert!(page.location_text(&first).is_none());
        let hit = copy(&page);
        assert_eq!(hit, "3:2:4");
        page.set_find_open(false);
        let PageRoute::Source(jump) = address(&mut page, &hit).route else {
            panic!()
        };
        assert!(page.jump_on_visible_page(jump));
        assert_eq!(page.column_range(2, "a雪🌱雪"), Some(8..11));
        assert_eq!(copy(&page), hit);
        page.set_rendered(true);
        assert_eq!(copy(&page), "3");
    }

    #[test]
    fn copy_position_excludes_pending_pages_failed_reloads_and_invalid_selections() {
        let mut page = trail_reader(3);
        let copy = |p: &Page| p.location_text(&p.location_identity);
        let previous = page.location_identity.clone();
        page.begin_read(Some(PageDestination::new(1)));
        assert_eq!(page.current_page_number(), Some(2));
        assert_eq!(copy(&page), None);
        let mut image = trail_page(1, 3);
        image.content = Content::Image {
            width: 1,
            height: 1,
            handle: iced::widget::image::Handle::from_rgba(1, 1, vec![0; 4]),
        };
        page.finish_read(Ok(image.clone()));
        assert_eq!(page.location_text(&previous), None);
        assert_eq!(copy(&page).as_deref(), Some("2"));
        page.finish_read(Ok(trail_page(1, 3)));
        page.click_line(1, false);
        assert_eq!(copy(&page).as_deref(), Some("2:1"));
        page.finish_read(Ok(image));
        assert_eq!(page.selection, None);
        assert_eq!(copy(&page).as_deref(), Some("2"));
        page.finish_read(Err("unreadable".into()));
        assert_eq!(copy(&page), None);

        page.finish_read(Ok(address_page(0, 3, "xy")));
        page.click_line(1, false);
        page.column = Some(SelectedColumn::Entered(3));
        assert_eq!(copy(&page), None);
        page.select_lines(LineSelection {
            anchor: 1,
            extent: 2,
        });
        assert_eq!(copy(&page), None);
        page.finish_read(Ok(trail_page(0, 1)));
        page.click_line(1, false);
        assert_eq!(copy(&page), None);
    }

    #[test]
    fn page_addresses_accept_bookmarks_relative_pages_and_unicode_coordinates() {
        let mut page = trail_reader(8);
        page.toggle_mark().unwrap();
        for (input, index) in [
            ("＃１：２：３", 0),
            ("４：２：３", 3),
            ("５０％：２：３", 3),
            ("．＋２：２：３", 2),
            ("＄：２：３", 7),
        ] {
            let target = address(&mut page, input);
            assert_eq!(target.index, index);
            assert_eq!(
                target.route,
                PageRoute::Source(SourceJump::Column { row: 2, column: 3 })
            );
        }
        for input in [
            "0:2",
            "9:2",
            ":2",
            "1:",
            "1:0",
            "1:1:0",
            "1:1:1:1",
            "1:1:2-3",
            "1:3-1",
            "1:1-2:3",
            "2:.-1",
            "1:@1",
            "1:1\n2",
            "1:1\u{202e}",
            "#2:1",
            "1:99999999999999999999999999999",
            "1:000000000000000000000000000000001",
        ] {
            page.page_input = page_jump_input(input);
            assert!(page.page_number().is_err(), "{input:?}");
        }
        assert_eq!(page.current_page_number(), Some(1));
        assert_eq!(page.visits.len(), 1);
    }

    #[test]
    fn page_address_selects_a_range_or_scalar_column_without_rewriting_a_bookmark() {
        let mut page = trail_reader(6);
        page.scroll_y = 97.;
        page.toggle_mark().unwrap();
        let target = address(&mut page, "3:2:3");
        let read = page.request_page(target);
        page.begin_read(read);
        let result = Ok(address_page(2, 6, "first\r\na雪🗂z\r\nlast"));
        assert_eq!(page.take_queued_page(&result), None);
        assert!(page.finish_read(result));
        assert_eq!(page.selected_text(), Some("a雪🗂z"));
        assert_eq!(page.column, Some(SelectedColumn::Entered(3)));
        assert_eq!(page.column_range(2, "a雪🗂z"), Some(4..8));
        assert_eq!(page.line_input, "2:3");
        page.scroll_y = 19.;
        page.toggle_mark().unwrap();
        page.set_rendered(true);
        for (input, text) in [
            ("#2:#L1-L2", "first\r\na雪🗂z"),
            ("３：２－３", "a雪🗂z\r\nlast"),
            ("3:$", "last"),
        ] {
            let PageRoute::Source(jump) = address(&mut page, input).route else {
                panic!()
            };
            assert!(page.jump_on_visible_page(jump));
            assert!(!page.markdown_rendered);
            assert_eq!(page.selected_text(), Some(text));
            assert_eq!(page.column, None);
        }
        assert_eq!(page.visits.len(), 2);
        assert_eq!(page.mark(2).unwrap().y, 19.);
        visit_step(&mut page, PageStep::Back);
        assert_eq!(page.scroll_y, 97.);
    }

    #[test]
    fn invalid_document_addresses_keep_selection_matches_scroll_and_forward_history() {
        let mut page = trail_reader(4);
        visit_step(&mut page, PageStep::Last);
        visit_step(&mut page, PageStep::Back);
        page.scroll_y = 60.;
        page.find_open = true;
        page.find_query = "page".into();
        page.update_matches();
        let hit = page.matches.navigate(FindMove::Next, None).unwrap();
        page.select_line(1);
        let identity = page.location_identity.clone();
        let PageRoute::Source(bad) = address(&mut page, "1:2").route else {
            panic!()
        };
        assert!(!page.jump_on_visible_page(bad));
        assert_eq!(page.page_input, "1:2");
        for input in ["2:2:1", "2:1:4", "2:3-4", "2:4"] {
            let target = address(&mut page, input);
            let read = page.request_page(target);
            page.begin_read(read);
            let result = Ok(address_page(1, 4, "雪\n\nlast"));
            assert_eq!(page.take_queued_page(&result), None);
            assert!(!page.finish_read(result));
            assert!(page.notice.as_ref().unwrap().contains("Page 2"));
            assert!(page.snapshot_current);
            assert_eq!(page.current_page_number(), Some(1));
            assert_eq!(page.scroll_y, 60.);
            assert_eq!(page.selected_text(), Some("page 0"));
            assert_eq!(page.matches.active(), Some(hit));
            assert!(Arc::ptr_eq(&identity, &page.location_identity));
            assert_eq!(page.step_target(PageStep::Forward).unwrap().index, 3);
        }
    }

    #[test]
    fn entering_only_the_pending_page_number_cancels_a_line_or_bookmark() {
        let mut page = trail_reader(4);
        visit_step(&mut page, PageStep::Next);
        page.scroll_y = 120.;
        page.toggle_mark().unwrap();
        for input in ["2:999", "#1"] {
            visit_step(&mut page, PageStep::First);
            let target = address(&mut page, input);
            page.begin_read(Some(target));
            let plain = address(&mut page, "2");
            assert_eq!(plain, PageDestination::new(1));
            assert_eq!(page.request_page(plain), None);
            assert!(page.page_input.is_empty());
            let result = Ok(trail_page(1, 4));
            assert_eq!(page.take_queued_page(&result), None);
            assert!(!page.finish_read(result));
            assert_eq!(page.current_page_number(), Some(2));
            assert_eq!(page.scroll_y, 0.);
            assert_eq!(page.selection, None);
            assert!(page.notice.is_none());
            assert_eq!(page.mark(1).unwrap().y, 120.);
            page.page_input = "2".into();
            assert_eq!(page.page_number(), Ok(None));
        }
    }

    #[test]
    fn queued_return_to_a_line_keeps_the_next_unsubmitted_page_draft() {
        let mut page = trail_reader(4);
        page.begin_read(Some(PageDestination::new(2)));
        let target = address(&mut page, "1: $");
        assert_eq!(target.route, PageRoute::Source(SourceJump::Last));
        assert_eq!(page.request_page(target), None);
        assert!(page.page_input.is_empty());
        page.page_input = "3:".into();
        let queued = page.take_queued_page(&Ok(trail_page(2, 4))).unwrap();
        let PageRoute::Source(jump) = queued.route else {
            panic!()
        };
        assert!(page.jump_on_visible_page(jump));
        assert_eq!(page.selected_text(), Some("page 0"));
        assert_eq!(page.page_input, "3:");
        assert_eq!(page.visits.len(), 1);
        assert!(page.snapshot_current);
    }

    #[test]
    fn pending_page_address_only_applies_to_its_final_matching_snapshot() {
        let mut page = trail_reader(4);
        page.begin_read(Some(PageDestination::new(1)));
        let target = address(&mut page, "2:1:2");
        assert_eq!(page.request_page(target), None);
        let target = address(&mut page, ".+1:2-3");
        assert_eq!(page.request_page(target), None);
        assert_eq!(page.take_queued_page(&Ok(trail_page(1, 4))), Some(target));
        page.begin_read(Some(target));
        let result = Ok(address_page(2, 4, "one\ntwo\nthree"));
        assert_eq!(page.take_queued_page(&result), None);
        assert!(page.finish_read(result));
        assert_eq!(page.selected_text(), Some("two\nthree"));
        assert_eq!(page.visits.len(), 2);
        page.begin_read(Some(PageDestination::new(3)));
        let target = address(&mut page, "4:1");
        assert_eq!(page.request_page(target), None);
        let fallback = Ok(address_page(0, 2, "replacement"));
        assert_eq!(page.take_queued_page(&fallback), None);
        assert!(!page.finish_read(fallback));
        assert_eq!(page.current_page_number(), Some(1));
        assert_eq!(page.selection, None);
        assert_eq!(page.visits.len(), 1);
        let target = address(&mut page, "2:1");
        page.begin_read(Some(target));
        let mut pic = trail_page(1, 2);
        pic.content = Content::Image {
            width: 1,
            height: 1,
            handle: iced::widget::image::Handle::from_rgba(1, 1, vec![0; 4]),
        };
        assert!(!page.finish_read(Ok(pic)));
        assert_eq!(page.current_page_number(), Some(1));
        assert!(page.notice.as_ref().unwrap().contains("image"));
        assert!(page.snapshot_current);
    }

    #[test]
    fn bookmarks_are_numbered_in_page_order_and_jump_in_both_directions() {
        let mut page = trail_reader(8);
        page.page_input = "#1".into();
        assert!(page.page_number().is_err());
        assert_eq!(page.step_target(PageStep::NextMark), None);
        visit_step(&mut page, PageStep::Last);
        page.toggle_mark().unwrap();
        assert_eq!(page.step_target(PageStep::PreviousMark), None);
        visit_step(&mut page, PageStep::First);
        page.page_input = "#1".into();
        page.toggle_mark().unwrap();
        assert!(page.page_input.is_empty());
        for (input, index) in [("#1", 0), ("＃２", 7)] {
            page.page_input = page_jump_input(input);
            assert_eq!(
                page.page_number(),
                Ok(Some(PageDestination::bookmark(index)))
            );
        }
        for input in ["#", "#0", "#3", "#-1", "##1", "#1%", "#1x"] {
            page.page_input = input.into();
            assert!(page.page_number().is_err(), "{input}");
        }
        visit_step(&mut page, PageStep::PreviousMark);
        assert_eq!(page.current_page_number(), Some(8));
        visit_step(&mut page, PageStep::NextMark);
        assert_eq!(page.current_page_number(), Some(1));
        page.page_input = "3".into();
        page.toggle_mark().unwrap();
        assert_eq!(page.page_input, "3");
        assert_eq!(page.marks.len(), 1);
        assert_eq!(page.marks[0].index, 7);
    }

    #[test]
    fn bookmarks_keep_the_original_viewport_independent_of_history() {
        let mut page = trail_reader(8);
        page.scroll_x = 18.;
        page.scroll_y = 160.;
        page.toggle_mark().unwrap();
        page.scroll_y = 320.;
        visit_step(&mut page, PageStep::Last);
        visit_step(&mut page, PageStep::PreviousMark);
        assert_eq!((page.scroll_x, page.scroll_y), (18., 160.));
        visit_step(&mut page, PageStep::Back);
        visit_step(&mut page, PageStep::Back);
        assert_eq!(page.scroll_y, 320.);
        visit_step(&mut page, PageStep::Last);
        visit_step(&mut page, PageStep::First);
        assert_eq!((page.scroll_x, page.scroll_y), (0., 0.));
        visit_step(&mut page, PageStep::Last);
        page.wrap_enabled = !page.wrap_enabled;
        visit_step(&mut page, PageStep::NextMark);
        assert_eq!((page.scroll_x, page.scroll_y), (0., 0.));
        assert_eq!(page.mark(0).unwrap().y, 160.);
    }

    #[test]
    fn bookmarks_survive_retry_but_expire_when_pagination_changes() {
        let mut page = trail_reader(5);
        page.toggle_mark().unwrap();
        page.begin_read(Some(PageDestination::new(3)));
        page.toggle_mark().unwrap();
        let back = page.step_target(PageStep::NextMark).unwrap();
        assert_eq!(back, PageDestination::bookmark(0));
        assert_eq!(page.request_page(back), None);
        assert_eq!(page.take_queued_page(&Ok(trail_page(3, 5))), Some(back));
        assert!(page.snapshot_current);
        assert_eq!(page.visits.len(), 1);
        page.begin_read(None);
        page.finish_read(Err("busy".into()));
        page.toggle_mark().unwrap();
        assert_eq!(page.marks.len(), 1);
        page.begin_read(None);
        page.finish_read(Ok(trail_page(0, 5)));
        assert_eq!(page.marks.len(), 1);
        page.begin_read(None);
        page.finish_read(Ok(trail_page(0, 4)));
        assert!(page.marks.is_empty());
        page.toggle_mark().unwrap();
        page.begin_read(None);
        page.finish_read(Ok(trail_page(0, 1)));
        page.toggle_mark().unwrap();
        assert!(page.marks.is_empty());
    }

    #[test]
    fn bookmark_can_replace_a_turn_or_reload_of_the_same_destination() {
        let mut page = trail_reader(5);
        visit_step(&mut page, PageStep::Next);
        page.scroll_y = 160.;
        page.toggle_mark().unwrap();
        visit_step(&mut page, PageStep::First);
        for requested in [Some(PageDestination::new(1)), None] {
            let visits = page.visits.len();
            page.scroll_y = 420.;
            page.begin_read(requested);
            page.page_input = "#1".into();
            let bookmark = page.page_number().unwrap().unwrap();
            assert_eq!(page.request_page(bookmark), None);
            assert!(page.page_input.is_empty());
            let result = Ok(trail_page(1, 5));
            assert_eq!(page.take_queued_page(&result), None);
            page.finish_read(result);
            assert_eq!(page.scroll_y, 160.);
            assert_eq!(page.visits.len(), visits + usize::from(requested.is_some()));
        }
        page.scroll_y = 330.;
        assert!(page.restore_bookmark(PageDestination::bookmark(1)));
        assert_eq!(page.scroll_y, 160.);
    }

    #[test]
    fn returning_to_the_active_visit_during_reload_keeps_live_scroll() {
        let mut page = trail_reader(5);
        page.scroll_y = 180.;
        page.begin_read(None);
        for step in [PageStep::Next, PageStep::Back] {
            let destination = page.step_target(step).unwrap();
            assert_eq!(page.request_page(destination), None);
        }
        let result = Ok(trail_page(0, 5));
        assert_eq!(page.take_queued_page(&result), None);
        page.finish_read(result);
        assert_eq!(page.scroll_y, 180.);
        assert_eq!(page.visits.len(), 1);
    }

    #[test]
    fn bookmarks_restore_rendered_markdown_only_in_the_same_layout() {
        let mut page = trail_reader(5);
        page.set_rendered(true);
        page.scroll_y = 200.;
        page.toggle_mark().unwrap();
        visit_step(&mut page, PageStep::Next);
        visit_step(&mut page, PageStep::PreviousMark);
        assert_eq!(page.scroll_y, 200.);
        page.set_rendered(false);
        assert_eq!(page.scroll_y, 0.);
        page.scroll_y = 99.;
        assert!(page.restore_bookmark(PageDestination::bookmark(0)));
        assert_eq!(page.scroll_y, 0.);
    }

    #[test]
    fn bookmark_limit_never_evicts_a_saved_page() {
        let mut page = trail_reader(MAX_PAGE_MARKS + 1);
        for _ in 0..MAX_PAGE_MARKS {
            page.toggle_mark().unwrap();
            visit_step(&mut page, PageStep::Next);
        }
        assert!(page.toggle_mark().is_err());
        assert_eq!(page.marks.len(), MAX_PAGE_MARKS);
        assert!(page.mark(0).is_some());
        visit_step(&mut page, PageStep::PreviousMark);
        page.toggle_mark().unwrap();
        visit_step(&mut page, PageStep::Last);
        page.toggle_mark().unwrap();
        assert_eq!(page.marks.len(), MAX_PAGE_MARKS);
        assert!(page.mark(MAX_PAGE_MARKS).is_some());
    }

    #[test]
    fn page_history_restores_each_visit_and_discards_only_a_committed_branch() {
        let mut page = trail_reader(8);
        page.scroll_x = 24.;
        page.scroll_y = 320.;
        visit_step(&mut page, PageStep::Last);
        assert_eq!((page.scroll_x, page.scroll_y), (0., 0.));
        page.scroll_y = 160.;
        visit_step(&mut page, PageStep::First);
        page.scroll_y = 48.;
        visit_step(&mut page, PageStep::Back);
        assert_eq!((page.current_page_number(), page.scroll_y), (Some(8), 160.));
        visit_step(&mut page, PageStep::Back);
        assert_eq!((page.scroll_x, page.scroll_y), (24., 320.));
        assert_eq!(page.step_target(PageStep::Back), None);
        visit_step(&mut page, PageStep::Forward);
        visit_step(&mut page, PageStep::Forward);
        assert_eq!(page.scroll_y, 48.);
        visit_step(&mut page, PageStep::Back);
        page.begin_read(None);
        page.finish_read(Ok(trail_page(7, 8)));
        assert_eq!(page.scroll_y, 160.);
        page.begin_read(Some(PageDestination::new(2)));
        let failure = Err("no longer available".into());
        assert_eq!(page.take_queued_page(&failure), None);
        page.finish_read(failure);
        assert_eq!(page.step_target(PageStep::Forward).unwrap().index, 0);
        visit_step(&mut page, PageStep::Previous);
        assert_eq!(page.step_target(PageStep::Forward), None);
        assert_eq!(page.current_page_number(), Some(7));
        page.wrap_enabled = true;
        visit_step(&mut page, PageStep::Back);
        assert_eq!(page.scroll_y, 0.);
    }

    #[test]
    fn history_skips_decoding_targets_and_distinguishes_nonadjacent_same_page_visits() {
        let mut page = trail_reader(8);
        page.scroll_y = 36.;
        visit_step(&mut page, PageStep::Last);
        visit_step(&mut page, PageStep::First);
        page.scroll_y = 72.;
        page.select_line(1);
        let first = page.step_target(PageStep::Back).unwrap();
        page.begin_read(Some(first));
        let second = page.step_target(PageStep::Back).unwrap();
        assert_eq!(second.index, 0);
        assert_eq!(second.visit(), Some(0));
        assert_eq!(page.request_page(second), None);
        assert_eq!(page.step_target(PageStep::Back), None);
        assert_eq!(page.take_queued_page(&Ok(trail_page(7, 8))), Some(second));
        page.begin_read(Some(second));
        let result = Ok(trail_page(0, 8));
        assert_eq!(page.take_queued_page(&result), None);
        page.finish_read(result);
        assert_eq!(page.scroll_y, 36.);
        assert!(page.selection.is_none());
        assert_eq!(page.visit, 0);
        page.begin_read(Some(PageDestination::new(3)));
        let cancel = page.step_target(PageStep::Back).unwrap();
        assert_eq!(cancel.index, 0);
        assert_eq!(page.request_page(cancel), None);
        assert_eq!(page.take_queued_page(&Ok(trail_page(3, 8))), Some(cancel));
        assert!(page.snapshot_current);
        assert_eq!(page.scroll_y, 36.);
        assert_eq!(page.visits.len(), 3);
        visit_step(&mut page, PageStep::Forward);
        visit_step(&mut page, PageStep::Forward);
        assert_eq!(page.scroll_y, 72.);
    }

    #[test]
    fn history_is_bounded_and_restarts_on_page_count_changes() {
        let mut page = trail_reader(1000);
        for _ in 0..MAX_PAGE_VISITS + 5 {
            visit_step(&mut page, PageStep::Next);
        }
        assert_eq!(page.visits.len(), MAX_PAGE_VISITS);
        assert_eq!(page.visits[0].index, 6);
        let index = page.target.document_page.unwrap();
        page.scroll_y = 300.;
        page.begin_read(None);
        page.finish_read(Ok(trail_page(index, 1001)));
        assert_eq!(page.scroll_y, 300.);
        assert_eq!(page.visits.len(), 1);
        assert_eq!(page.step_target(PageStep::Back), None);
        visit_step(&mut page, PageStep::Last);
        page.scroll_y = 180.;
        page.begin_read(page.step_target(PageStep::Back));
        let shorter = Ok(trail_page(0, 2));
        assert_eq!(page.take_queued_page(&shorter), None);
        page.finish_read(shorter);
        assert_eq!(page.current_page_number(), Some(1));
        assert_eq!(page.scroll_y, 0.);
        assert_eq!(page.step_target(PageStep::Forward), None);
        assert_eq!(page.step_target(PageStep::Back), None);
        page.finish_read(Ok(trail_page(0, 1)));
        assert!(page.visits.is_empty());
    }

    #[test]
    fn rapid_document_turns_skip_intermediate_pages_and_reverse_to_the_visible_page() {
        let path = Path::new("/tmp/book.cbz");
        let mut page = Page::new(1, 2, ReadTarget::codex_document(path).unwrap(), false, 600.);
        let comic = |index| {
            Ok(Preview::new(
                path.into(),
                Content::Text(format!("page {index}")),
                None,
                Some(DocumentPage {
                    label: "CBZ".into(),
                    index,
                    pages: 9,
                }),
            ))
        };
        page.finish_read(comic(0));
        page.select_line(1);
        page.scroll_y = 72.;
        let step = |p: &mut Page, step| p.step_target(step).and_then(|i| p.request_page(i));
        let first = step(&mut page, PageStep::Next);
        assert_eq!(first, Some(PageDestination::new(1)));
        page.begin_read(first);
        for action in [
            PageStep::Next,
            PageStep::Next,
            PageStep::Next,
            PageStep::Previous,
        ] {
            assert_eq!(step(&mut page, action), None);
        }
        assert_eq!(page.current_page_number(), Some(4));
        assert_eq!(page.target.document_page, Some(0));
        assert_eq!(
            page.take_queued_page(&comic(1)),
            Some(PageDestination::new(3))
        );
        page.begin_read(Some(PageDestination::new(3)));
        assert_eq!(step(&mut page, PageStep::Last), None);
        assert_eq!(page.current_page_number(), Some(9));
        assert_eq!(page.step_target(PageStep::Next), None);
        assert_eq!(step(&mut page, PageStep::First), None);
        assert_eq!(page.step_target(PageStep::Previous), None);
        assert_eq!(
            page.take_queued_page(&comic(3)),
            Some(PageDestination::new(0))
        );
        assert!(page.pending_turn.is_none());
        assert!(page.snapshot_current);
        assert_eq!(page.selected_text(), Some("page 0"));
        assert_eq!(page.scroll_y, 72.);
        assert_eq!(page.default_app_path().as_deref(), Some(path));
    }

    #[test]
    fn document_turns_validate_jumps_and_drop_stale_destinations() {
        let path = Path::new("/tmp/report.pdf");
        let mut page = Page::new(1, 2, ReadTarget::codex_document(path).unwrap(), false, 600.);
        let pdf = |index, pages| {
            Ok(Preview::new(
                path.into(),
                Content::Text(format!("page {index}")),
                None,
                Some(DocumentPage {
                    label: "PDF".into(),
                    index,
                    pages,
                }),
            ))
        };
        page.finish_read(pdf(0, 8));
        page.begin_read(Some(PageDestination::new(1)));
        page.page_input = "7".into();
        assert_eq!(
            page.request_page(page.page_number().unwrap().unwrap()),
            None
        );
        assert!(page.page_input.is_empty());
        page.page_input = "9".into();
        assert!(page.page_number().is_err());
        assert_eq!(page.current_page_number(), Some(7));
        page.page_input = ".+2".into();
        assert!(page.page_number().is_err());
        page.page_input = ".-5".into();
        assert_eq!(page.page_number(), Ok(Some(PageDestination::new(1))));
        assert_eq!(
            page.request_page(page.page_number().unwrap().unwrap()),
            None
        );
        let second = pdf(1, 8);
        assert_eq!(page.take_queued_page(&second), None);
        page.finish_read(second);
        assert_eq!(page.current_page_number(), Some(2));

        page.begin_read(Some(PageDestination::new(2)));
        assert_eq!(page.request_page(PageDestination::new(6)), None);
        let failed = Err("unreadable".to_owned());
        assert_eq!(page.take_queued_page(&failed), None);
        page.finish_read(failed);
        assert!(!page.snapshot_current);
        assert_eq!(page.current_page_number(), Some(2));
        assert_eq!(
            page.request_page(PageDestination::new(4)),
            Some(PageDestination::new(4))
        );
        page.begin_read(Some(PageDestination::new(4)));
        assert_eq!(page.request_page(PageDestination::new(7)), None);
        let smaller = pdf(0, 2);
        assert_eq!(page.take_queued_page(&smaller), None);
        page.finish_read(smaller);
        assert_eq!(page.current_page_number(), Some(1));
        page.begin_read(None);
        assert_eq!(page.request_page(PageDestination::new(1)), None);
        let mut panel = Panel {
            page: Some(page),
            reader: Some((1, 2)),
            ..Panel::default()
        };
        assert!(panel.accept_completion(1, 2, Some(7)).is_none());
        assert!(panel.page.as_ref().unwrap().pending_turn.is_none());
        panel.close();
        assert!(panel.accept_completion(1, 2, Some(1)).is_none());
        assert!(panel.page.is_none());
    }

    #[test]
    fn stale_page_reloads_first_page_and_disables_page_focus_when_shrunk() {
        let f = Fixture::new();
        let path = f.0.join("report.csv");
        std::fs::write(&path, "Item,Sales\nNew,8\n").unwrap();
        let mut target = ReadTarget::codex_document(&path).unwrap();
        target.document_page = Some(3);
        let mut page = Page::new(1, 2, target.clone(), false, 600.);
        if !Path::new("/usr/bin/python3").exists() {
            return;
        }
        page.finish_read(target.load());
        assert_eq!(page.current_page_number(), None);
        assert_eq!(page.target.document_page, Some(0));
        assert!(matches!(&page.phase, Phase::Ready(Preview {
            content: Content::Text(text), document: Some(doc), ..
        }) if text.contains("New") && doc.pages == 1 && doc.index == 0));
        std::fs::remove_file(&path).unwrap();
        assert!(page.target.clone().load().is_err());
    }

    #[test]
    fn desktop_failure_stays_with_the_initiating_preview() {
        let fixture = Fixture::new();
        // A missing file fails in the worker before xdg-open can run.
        let path = fixture.0.join("missing.pdf");
        let mut page = Page::new(
            1,
            2,
            ReadTarget::codex_document(&path).unwrap(),
            false,
            600.,
        );
        page.pending_open = Some(codex_document::open_default(&path).unwrap());
        let mut panel = Panel {
            page: Some(page),
            ..Panel::default()
        };
        assert!(panel.opening_file());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !panel.poll_default_app() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(!panel.opening_file());
        assert!(panel.page.as_ref().unwrap().open_error.is_some());
        panel.page.as_mut().unwrap().pending_open =
            Some(codex_document::open_default(&path).unwrap());
        panel.close();
        panel.page = Some(text_page("replacement"));
        assert!(!panel.poll_default_app());
        assert!(panel.page.as_ref().unwrap().open_error.is_none());
    }

    #[test]
    fn preview_find_chords_defer_to_bindings_and_preserve_numpad_digits() {
        use crate::keybindings::{Command, KeyBindings};
        use keyboard::{
            key::{Code, Named, Physical},
            Event, Key, Location, Modifiers,
        };
        let event = |named, modifiers| Event::KeyPressed {
            key: Key::Named(named),
            modified_key: Key::Named(named),
            physical_key: Physical::Code(Code::Home),
            location: Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        };
        let mut bindings = KeyBindings::default_bindings();
        for (key, movement) in [
            (Named::Home, FindMove::First),
            (Named::End, FindMove::Last),
            (Named::ArrowUp, FindMove::PreviousRow),
            (Named::ArrowDown, FindMove::NextRow),
        ] {
            assert!(
                matches!(preview_find_motion(&bindings, &event(key, Modifiers::CTRL)),
                Some(Action::FindNavigate(found)) if found == movement)
            );
            for mods in [
                Modifiers::NONE,
                Modifiers::CTRL | Modifiers::ALT,
                Modifiers::CTRL | Modifiers::SHIFT,
            ] {
                assert!(preview_find_motion(&bindings, &event(key, mods)).is_none());
            }
        }
        let mut digit = event(Named::Home, Modifiers::CTRL);
        if let Event::KeyPressed {
            location,
            modified_key,
            ..
        } = &mut digit
        {
            *location = Location::Numpad;
            *modified_key = Key::Character("7".into());
        }
        assert!(preview_find_motion(&bindings, &digit).is_none());
        bindings
            .bindings
            .insert("ctrl+home".into(), "pane:focus_left".into());
        bindings
            .bindings
            .insert("ctrl+down".into(), "terminal:prompt_next".into());
        assert!(matches!(
            preview_find_motion(&bindings, &event(Named::Home, Modifiers::CTRL)),
            Some(Action::WorkspaceNavigation(Command::PaneFocusLeft))
        ));
        assert!(
            preview_find_motion(&bindings, &event(Named::ArrowDown, Modifiers::CTRL)).is_none()
        );
        let help = preview_find_hint(&bindings);
        assert!(help.contains("Ctrl+End") && help.contains("Ctrl+Up"));
        assert!(!help.contains("Ctrl+Home") && !help.contains("Ctrl+Down"));
    }

    #[test]
    fn numbered_find_chord_respects_existing_bindings() {
        use crate::keybindings::{Command, KeyBindings};
        use keyboard::{
            key::{Code, Physical},
            Event, Key, Location, Modifiers,
        };
        let page = text_page("item");
        let key = |modifiers| Event::KeyPressed {
            key: Key::Character("g".into()),
            modified_key: Key::Character("g".into()),
            physical_key: Physical::Code(Code::KeyG),
            location: Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        };
        let mut bindings = KeyBindings::default_bindings();
        assert!(matches!(
            preview_number_shortcut(&bindings, &page, &key(Modifiers::ALT)),
            Some(Action::BeginNumber(identity, _)) if Arc::ptr_eq(&identity, &page.match_identity)
        ));
        assert!(preview_find_hint(&bindings).contains("Alt+G"));
        for mods in [
            Modifiers::NONE,
            Modifiers::CTRL,
            Modifiers::ALT | Modifiers::SHIFT,
        ] {
            assert!(preview_number_shortcut(&bindings, &page, &key(mods)).is_none());
        }
        bindings
            .bindings
            .insert("alt+g".into(), "pane:focus_left".into());
        assert!(matches!(
            preview_number_shortcut(&bindings, &page, &key(Modifiers::ALT)),
            Some(Action::WorkspaceNavigation(Command::PaneFocusLeft))
        ));
        assert!(!preview_find_hint(&bindings).contains("Alt+G"));
        assert!(preview_find_hint(&bindings).contains("@N"));
        bindings
            .bindings
            .insert("alt+g".into(), "terminal:prompt_next".into());
        assert!(preview_number_shortcut(&bindings, &page, &key(Modifiers::ALT)).is_none());
    }

    #[test]
    fn preview_hit_chords_respect_rebindings_and_do_not_shadow_location_or_line_copy() {
        use crate::keybindings::{Command, KeyBindings};
        use keyboard::{
            key::{Code, Physical},
            Event, Key, Location, Modifiers,
        };
        let page = text_page("x");
        let event = |modifiers| Event::KeyPressed {
            key: Key::Character("y".into()),
            modified_key: Key::Character("Y".into()),
            physical_key: Physical::Code(Code::KeyY),
            location: Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        };
        let mut bindings = KeyBindings::default_bindings();
        let ctrl = Modifiers::CTRL;
        for mods in [
            ctrl | Modifiers::ALT,
            ctrl | Modifiers::SHIFT,
            Modifiers::NONE,
        ] {
            assert!(preview_hit_shortcut(&bindings, &page, &event(mods)).is_none());
        }
        for (mods, part) in [
            (ctrl, HitCopy::Current),
            (ctrl | Modifiers::SHIFT | Modifiers::ALT, HitCopy::All),
        ] {
            assert!(
                matches!(preview_hit_shortcut(&bindings, &page, &event(mods)), Some(Action::CopyHits(act, id)) if act == part && Arc::ptr_eq(&id, page.hit_identity(part)))
            );
            assert!(preview_find_hint(&bindings).contains(part.shortcut()));
            bindings
                .bindings
                .insert(part.binding().into(), "pane:focus_left".into());
            assert!(matches!(
                preview_hit_shortcut(&bindings, &page, &event(mods)),
                Some(Action::WorkspaceNavigation(Command::PaneFocusLeft))
            ));
            assert!(!preview_find_hint(&bindings).contains(part.shortcut()));
        }
    }

    #[test]
    fn codex_document_regains_escape_after_external_viewer_only_for_same_view() {
        use keyboard::key::{Code, Physical};
        let mut panel = Panel {
            page: Some(Page::new(
                1,
                1,
                ReadTarget::codex_document(Path::new("/tmp/report.pdf")).unwrap(),
                false,
                600.0,
            )),
            keyboard_owner: Some(KeyboardOwner {
                window: iced::window::Id::unique(),
                attachment: crate::terminal_attachment::TerminalViewAttachment::new(1).ticket(),
                view_token: 1,
                suspended: false,
            }),
            ..Panel::default()
        };
        let (press, release) = escape_events(Physical::Code(Code::Escape), false);
        assert_eq!(panel.route_escape(&press, false), EscapeAction::Consume);
        panel.sync_keyboard_focus(true, false);
        assert!(!panel.owns_keyboard());
        panel.sync_keyboard_focus(true, true);
        assert!(panel.owns_keyboard());
        assert_eq!(panel.route_escape(&release, false), EscapeAction::Consume);
        assert_eq!(panel.route_escape(&press, false), EscapeAction::Consume);
        assert_eq!(panel.route_escape(&release, false), EscapeAction::Close);

        panel.sync_keyboard_focus(true, false);
        panel.sync_keyboard_focus(false, false);
        panel.sync_keyboard_focus(true, true);
        assert!(!panel.owns_keyboard());
        assert_eq!(panel.route_escape(&press, false), EscapeAction::Pass);
    }

    #[test]
    fn preview_escape_closes_only_on_its_own_release() {
        use keyboard::key::{Code, Physical};
        let mut panel = Panel {
            keyboard_owner: Some(KeyboardOwner {
                window: iced::window::Id::unique(),
                attachment: crate::terminal_attachment::TerminalViewAttachment::new(1).ticket(),
                view_token: 1,
                suspended: false,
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
