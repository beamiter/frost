//! Read-only content for the local Codex sidebar. Called after the terminal
//! verifies the gesture, foreground process, file and restored reader frame.
//! Keep in sync across Anvil, Forge, Ember, Frost and Aether.
use jterm_core::codex_preview::Action;
use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};

const TEXT_LIMIT: usize = 192 * 1024;
// Native source previews scan at most this much input for page boundaries.
// Decoder fallbacks and larger files retain the original prefix-only budget.
const SOURCE_LIMIT: usize = 4 * 1024 * 1024;
const PIXELS: usize = 4 * 1024 * 1024;

pub(crate) struct Document {
    pub label: String,
    pub pages: usize,
    pub content: Content,
}

pub(crate) enum Content {
    Text(String),
    Image {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
}

// The core also returns System for Folder and Vim for source, CSV and ZIP.
// Use the initiating intent, never just the type of the resolved target.
pub(crate) fn native_open(action: Action) -> bool {
    matches!(
        action,
        Action::Open
            | Action::Click {
                row: 0,
                double: true,
                ..
            }
            | Action::Click {
                row: 1..,
                double: false,
                ..
            }
    )
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

pub(crate) fn is_html(path: &Path) -> bool {
    matches!(extension(path).as_str(), "html" | "htm" | "xhtml")
}

fn kind(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "png" | "apng" | "jpeg" | "jpg" | "jpe" | "jfif" | "gif" | "webp" | "bmp" | "ico"
        | "icns" | "tiff" | "tif" | "avif" | "jp2" | "ppm" | "pgm" | "pbm" | "pnm" | "tga"
        | "psd" | "xbm" | "xpm" | "pcx" | "dds" | "svg" | "svgz" => "image",
        "pdf" => "pdf",
        "kra" | "krz" | "ora" | "sketch" | "odg" | "otg" | "fcstd" | "3mf" => "drawing",
        "docx" | "docm" | "dotx" | "dotm" | "pptx" | "pptm" | "ppsx" | "ppsm" | "potx" | "potm"
        | "xlsx" | "xlsm" | "xltx" | "xltm" | "odt" | "ods" | "odp" | "epub" => "office",
        "zip" | "jar" | "apk" | "whl" | "cbz" | "tar" | "tgz" | "gz" | "bz2" | "xz" | "tbz"
        | "tbz2" | "txz" | "ipa" | "aab" | "vsix" | "xpi" | "nupkg" | "war" | "ear" | "kmz" => {
            "archive"
        }
        "json" | "topojson" | "ipynb" | "plist" => "data",
        "geojson" | "gpx" | "kml" => "map",
        "stl" | "obj" | "ply" => "model",
        "npy" | "npz" => "array",
        "ics" | "ifb" | "vcf" | "vcard" => "organizer",
        "csv" | "tsv" | "tab" | "psv" | "jsonl" | "ndjson" | "log" | "srt" | "vtt" | "lrc" => {
            "records"
        }
        "db" | "db3" | "sqlite" | "sqlite3" => "database",
        "eml" => "message",
        "mp4" | "m4v" | "webm" | "mov" | "mkv" | "avi" | "flv" | "mpeg" | "mpg" | "ogv" | "3gp"
        | "wmv" | "m2ts" | "vob" => "video",
        "mp3" | "mp2" | "wav" | "flac" | "opus" | "ogg" | "oga" | "aac" | "aiff" | "aif"
        | "m4a" | "m4b" | "weba" | "wma" | "mka" | "ac3" => "audio",
        "ttf" | "otf" | "ttc" => "font",
        _ => return None,
    })
}

pub(crate) fn prefers_document(path: &Path) -> bool {
    kind(&extension(path)).is_some()
}

pub(crate) fn artifact(uri: &str) -> Result<PathBuf, &'static str> {
    let name = jterm_core::artifact_uri::artifact_path(uri)?;
    let path = Path::new("/mnt/data").join(name.as_ref());
    if !prefers_document(&path)
        && !matches!(
            extension(&path).as_str(),
            "txt"
                | "md"
                | "markdown"
                | "log"
                | "doc"
                | "xls"
                | "ppt"
                | "mdx"
                | "yaml"
                | "yml"
                | "toml"
                | "xml"
                | "css"
                | "html"
                | "htm"
                | "xhtml"
                | "rs"
                | "py"
                | "js"
                | "jsx"
                | "ts"
                | "tsx"
                | "sql"
                | "diff"
                | "patch"
                | "go"
                | "c"
                | "cpp"
                | "h"
                | "hpp"
                | "java"
                | "sh"
                | "rb"
                | "swift"
                | "kt"
                | "vue"
                | "svelte"
                | "lua"
                | "zig"
        )
    {
        return Err("此文件类型不支持单击预览。");
    }
    // The actual read and any subsequent desktop open each recheck every
    // component. Never canonicalize an artifact through a symlink.
    Ok(path)
}

// Hold each directory until the next component is pinned. O_PATH avoids even
// invoking device open handlers. A read always uses the checked descriptor.
fn regular(path: &Path) -> io::Result<File> {
    let invalid = || io::Error::other("Expected a local regular file without symlinks");
    if !path.is_absolute()
        || path.as_os_str().len() > 4096
        || path.to_str().is_none_or(|s| {
            s.ends_with('/')
                || s.ends_with("/.")
                || s.chars().any(|c| {
                    c.is_control()
                        || jterm_core::review_input::is_terminal_visual_spoofing_character(c)
                })
        })
    {
        return Err(invalid());
    }
    let mut held = File::open("/")?;
    for part in path.components().skip(1) {
        let Component::Normal(name) = part else {
            return Err(invalid());
        };
        let next = PathBuf::from(format!("/proc/self/fd/{}", held.as_raw_fd())).join(name);
        held = File::options()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
            .open(next)?;
        if held.metadata()?.is_symlink() {
            return Err(invalid());
        }
    }
    if !held.metadata()?.is_file() {
        return Err(invalid());
    }
    File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(format!("/proc/self/fd/{}", held.as_raw_fd()))
}

/// Some xdg-open backends stay alive for the lifetime of the viewer. Only
/// the worker waits for exit. Dropping this handle never closes that viewer.
#[derive(Clone, Debug)]
pub(crate) struct OpenRequest(Arc<OnceLock<Result<(), String>>>);

impl OpenRequest {
    pub(crate) fn poll(&self) -> Option<Result<(), String>> {
        self.0.get().cloned()
    }

    fn start(path: &Path, mut opener: Command) -> Result<Self, String> {
        let result = Arc::new(OnceLock::new());
        let worker = Arc::clone(&result);
        let path = path.to_owned();
        std::thread::Builder::new()
            .name("codex-default-app".into())
            .spawn(move || {
                let _ = worker.set(launch(&path, &mut opener));
            })
            .map_err(|e| format!("Could not start the file opener: {e}"))?;
        Ok(Self(result))
    }
}

fn launch(path: &Path, opener: &mut Command) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let file = regular(path).map_err(|e| format!("Could not open local file: {e}"))?;
    let permissions = file.metadata().map_err(|e| e.to_string())?.permissions();
    if permissions.mode() & 0o111 != 0 {
        return Err("Executable files cannot be opened here".into());
    }
    let status = opener
        .arg(path)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("Could not start xdg-open: {e}"))?;
    if status.success() {
        return Ok(());
    }
    Err(match status.code() {
        Some(2) => "The file no longer exists.".into(),
        Some(3) => {
            "No default app or desktop tool available. Check file associations and xdg-utils."
                .into()
        }
        _ => format!(
            "Could not open file. Check the default app for this file type (xdg-open: {status})."
        ),
    })
}

/// Only an explicit gesture can hand the literal local path to the desktop.
pub(crate) fn open_default(path: &Path) -> Result<OpenRequest, String> {
    if extension(path) == "desktop" {
        return Err("Desktop launchers cannot be opened here".into());
    }
    OpenRequest::start(path, Command::new("/usr/bin/xdg-open"))
}

fn escape_for_display(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_control() && !matches!(c, '\n' | '\t');
    }
    c.is_control()
        || jterm_core::review_input::is_terminal_visual_spoofing_character(c)
        || matches!(c, '\u{2028}' | '\u{2029}')
}

fn visible(text: &str) -> String {
    visible_normalized(&text.replace("\r\n", "\n"))
}

fn visible_normalized(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if escape_for_display(c) {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
        if out.len() > TEXT_LIMIT {
            out.push_str("\n… [preview truncated]");
            break;
        }
    }
    out
}

// Count the bytes as displayed, not the encoded file bytes. Keep only the
// requested slice and the last complete line boundary, even for a long
// sequence of controls that expands considerably when escaped.
fn source_window(text: &str, page: usize, limit: usize) -> Option<(&str, usize)> {
    // One Unicode scalar or its \u{10ffff} escape must always fit.
    assert!(limit >= 10);
    let (mut start, mut used, mut current) = (0, 0, 0);
    let mut line_break: Option<(usize, usize)> = None;
    let mut selected = None;
    let displayed_bytes = |ch: char| {
        if escape_for_display(ch) {
            ch.escape_unicode().len()
        } else {
            ch.len_utf8()
        }
    };
    for (index, ch) in text.char_indices() {
        let width = displayed_bytes(ch);
        if used + width > limit {
            // Only move an entire line if it fits on the next page.
            // Otherwise use the remaining space for its first fragment.
            let (end, consumed) = line_break
                .take()
                .filter(|&(end, _)| {
                    let line = text[end..].split_inclusive('\n').next().unwrap_or_default();
                    line.len() <= limit && line.chars().map(displayed_bytes).sum::<usize>() <= limit
                })
                .unwrap_or((index, used));
            if current == page {
                selected = Some(&text[start..end]);
            }
            current += 1;
            start = end;
            used -= consumed;
        }
        used += width;
        if ch == '\n' {
            line_break = Some((index + ch.len_utf8(), used));
        }
    }
    if current == page {
        selected = Some(&text[start..]);
    }
    selected.map(|slice| (slice, current + 1))
}

fn utf16_source(bytes: &[u8], truncated: bool) -> Option<String> {
    let convert = match bytes.get(..2)? {
        [0xff, 0xfe] => u16::from_le_bytes,
        [0xfe, 0xff] => u16::from_be_bytes,
        _ => return None,
    };
    let (pairs, remainder) = bytes[2..].as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let mut units: Vec<_> = pairs.iter().copied().map(convert).collect();
    if truncated && matches!(units.last(), Some(0xd800..=0xdbff)) {
        units.pop();
    }
    String::from_utf16(&units)
        .ok()
        .filter(|s| !s.contains('\0'))
}

fn decode_source(bytes: &[u8], truncated: bool) -> Option<(&'static str, Cow<'_, str>)> {
    if let Some(text) = utf16_source(bytes, truncated) {
        return Some(("UTF-16", Cow::Owned(text)));
    }
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) if truncated && e.error_len().is_none() => {
            std::str::from_utf8(&bytes[..e.valid_up_to()]).ok()?
        }
        _ => return None,
    };
    (!text.contains('\0')).then_some(("Source", Cow::Borrowed(text)))
}

fn source(file: File, size: u64, requested: Option<usize>) -> Result<Document, String> {
    use std::fmt::Write;
    let limit = if requested.is_some() && size <= SOURCE_LIMIT as u64 {
        SOURCE_LIMIT
    } else {
        TEXT_LIMIT
    };
    let page = requested.unwrap_or_default();
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let mut truncated = bytes.len() > limit;
    if truncated {
        // The file may have grown past SOURCE_LIMIT after metadata().
        bytes.truncate(TEXT_LIMIT);
    }
    let decoded = decode_source(&bytes, truncated).or_else(|| {
        // An incomplete edit beyond the old prefix must not turn a
        // previously readable file into a hex dump.
        if bytes.len() <= TEXT_LIMIT {
            return None;
        }
        truncated = true;
        decode_source(&bytes[..TEXT_LIMIT], true)
    });
    let Some((encoding, text)) = decoded else {
        if page != 0 {
            return Err(PAGE_MISSING.into());
        }
        let mut out = String::new();
        for (i, row) in bytes[..bytes.len().min(4096)].chunks(16).enumerate() {
            let _ = write!(out, "{:08x}   ", i * 16);
            for b in row {
                let _ = write!(out, "{b:02x} ");
            }
            out.push('\n');
        }
        return Ok(Document {
            label: format!("Hex · {size} B · first 4 KiB"),
            pages: 1,
            content: Content::Text(out),
        });
    };
    let normalized = text.replace("\r\n", "\n");
    let (slice, pages) = if requested.is_some() && !truncated {
        source_window(&normalized, page, TEXT_LIMIT)
    } else {
        (page == 0).then_some((normalized.as_str(), 1))
    }
    .ok_or(PAGE_MISSING)?;
    let display = visible_normalized(slice);
    // Paged coordinates are local. Only unmodified, single-page UTF-8
    // text may export a line number as an absolute source location.
    let label = if truncated {
        format!("{encoding} · partial")
    } else if pages > 1 {
        format!("{encoding} · paged")
    } else if display != slice {
        format!("{encoding} · escaped")
    } else {
        encoding.into()
    };
    Ok(Document {
        label,
        pages,
        content: Content::Text(display),
    })
}

fn decode(bytes: &[u8], page: usize) -> Option<Document> {
    let end = bytes.iter().take(256).position(|b| *b == b'\n')?;
    let mut header = std::str::from_utf8(&bytes[..end]).ok()?.splitn(4, ' ');
    let pages: usize = header.next()?.parse().ok()?;
    let width: u32 = header.next()?.parse().ok()?;
    let height: u32 = header.next()?.parse().ok()?;
    let label = visible(header.next()?);
    if page >= pages || pages > 10000 || label.is_empty() {
        return None;
    }
    let data = &bytes[end + 1..];
    let content = match (width, height) {
        (0, 0) if data.len() <= TEXT_LIMIT * 4 => {
            Content::Text(visible(std::str::from_utf8(data).ok()?))
        }
        (1..=4096, 1..=4096)
            if width * height <= PIXELS as u32 && data.len() == (width * height * 4) as usize =>
        {
            Content::Image {
                width,
                height,
                rgba: data.to_vec(),
            }
        }
        _ => return None,
    };
    Some(Document {
        label,
        pages,
        content,
    })
}

/// A valid document has fewer pages now. Only this error permits a retry on page one.
pub(crate) const PAGE_MISSING: &str = "The requested page no longer exists.";

pub(crate) fn load_current(path: &Path, page: usize) -> Result<(usize, Document), String> {
    match load(path, page) {
        Err(error) if page > 0 && error == PAGE_MISSING => load(path, 0).map(|doc| (0, doc)),
        result => result.map(|doc| (page, doc)),
    }
}

/// Worker thread only. The helper receives stdin, never the path. Keep both
/// input size and the protocol bounded even for corrupt files or codecs.
pub(crate) fn load(path: &Path, page: usize) -> Result<Document, String> {
    let file = regular(path).map_err(|e| e.to_string())?;
    let size = file.metadata().map_err(|e| e.to_string())?.len();
    let ext = extension(path);
    let Some(kind) = kind(&ext) else {
        return source(file, size, Some(page));
    };
    // Notebook source previews must never fall back to serialized outputs.
    if page == 0
        && ext != "ipynb"
        && (matches!(kind, "data" | "records" | "database" | "message" | "map") || ext == "svg")
    {
        // Preserve a useful source preview if the optional renderer is
        // unavailable, the file is large or the edit is incomplete.
        use std::io::Seek;
        let mut original = file.try_clone().map_err(|e| e.to_string())?;
        return render(file, size, kind, &ext, page).or_else(|_| {
            original.rewind().map_err(|e| e.to_string())?;
            source(original, size, None)
        });
    }
    render(file, size, kind, &ext, page)
}

fn render(file: File, size: u64, kind: &str, ext: &str, page: usize) -> Result<Document, String> {
    let limit = match kind {
        "video" | "audio" => 1024,
        "drawing" => 256,
        "archive" if ext == "cbz" => 256,
        "data" | "message" | "map" | "organizer" => 4,
        "records" | "model" => 16,
        "database" | "array" => 32,
        _ => 64,
    };
    if size > limit * 1024 * 1024 || page >= 10000 {
        return Err(format!(
            "Outside preview limits ({limit} MiB, 10,000 pages)"
        ));
    }
    let mut child = Command::new("/usr/bin/python3")
        .args([
            "-I",
            "-B",
            "-c",
            include_str!("codex_document.py"),
            kind,
            ext,
        ])
        .arg(page.to_string())
        .current_dir("/")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .stdin(file)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Preview requires system Python 3: {e}"))?;
    let mut bytes = Vec::new();
    let result = child
        .stdout
        .take()
        .unwrap()
        .take((PIXELS * 4 + 257) as u64)
        .read_to_end(&mut bytes);
    let status = child.wait().map_err(|e| e.to_string())?;
    result.map_err(|e| e.to_string())?;
    if status.code() == Some(42) && page > 0 && bytes.is_empty() {
        return Err(PAGE_MISSING.into());
    }
    if status.success() {
        if let Some(document) = decode(&bytes, page) {
            return Ok(document);
        }
    }
    let hint = match kind {
        "pdf" => "PDF · check poppler-utils or password protection",
        "audio" | "video" => "Media · check FFmpeg and codecs",
        "image" | "font" => "Image or font · check Pillow or GdkPixbuf loaders",
        "model" => "Check Pillow and mesh limits (20,000 faces, ASCII PLY)",
        "array" => "Unsupported, damaged or oversized NumPy array",
        "organizer" => "Unsupported or incomplete calendar or contact",
        _ => "Unsupported, damaged or oversized document",
    };
    Err(format!("Preview unavailable. {hint}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn intent_is_separate_from_the_resolved_file_type() {
        let click = |row, double| Action::Click {
            row,
            col: 1,
            double,
        };
        for gesture in [Action::Open, click(0, true), click(10, false)] {
            assert!(native_open(gesture));
        }
        for gesture in [
            Action::Edit,
            Action::EditSelection,
            Action::Folder,
            click(10, true),
            click(0, false),
        ] {
            assert!(!native_open(gesture));
        }
        assert!(is_html(Path::new("x.XHTML")));
        assert!(!is_html(Path::new("x.tsx")));
        assert!(prefers_document(Path::new("x.Xlsx")));
        assert_eq!(
            artifact("sandbox:/mnt/data/a%20b.pdf#page=2").unwrap(),
            Path::new("/mnt/data/a b.pdf")
        );
        for bad in [
            "file:///etc/passwd",
            "sandbox:/mnt/data/%2e%2e/a.pdf",
            "sandbox:/mnt/data/a.desktop",
        ] {
            assert!(artifact(bad).is_err());
        }
    }

    #[test]
    fn unicode_sources_and_new_document_routes() {
        assert_eq!(utf16_source(b"\xff\xfe-N", false).as_deref(), Some("中"));
        assert_eq!(
            utf16_source(b"\xfe\xffN-\xd8\0", true).as_deref(),
            Some("中")
        );
        assert!(utf16_source(b"\xff\xfe\0\xd8", false).is_none());
        assert!(utf16_source(b"\xfe\xff\0", false).is_none());
        for name in [
            "case.SQLite3",
            "layers.ORA",
            "design.kra",
            "painting.krz",
            "ui.sketch",
            "draft.odg",
            "template.otg",
            "part.FCStd",
            "print.3mf",
            "book.CBZ",
            "data.PSV",
            "data.tab",
            "export.EML",
            "test.XLSM",
            "data.plist",
            "a.vsix",
            "route.GPX",
            "area.geojson",
            "places.kml",
            "part.obj",
            "part.STL",
            "part.ply",
            "matrix.npy",
            "arrays.npz",
            "event.ics",
            "free.ifb",
            "team.vcf",
            "team.vcard",
        ] {
            assert!(prefers_document(Path::new(name)));
        }
    }

    #[test]
    fn local_artifact_keeps_the_original_path_across_views() {
        let dir = std::env::temp_dir().join(format!("codex-view-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("Team calendar.ics");
        let first = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nSUMMARY:One\nEND:VEVENT\n";
        fs::write(
            &file,
            format!("{first}BEGIN:VEVENT\nSUMMARY:Two\nEND:VEVENT\nEND:VCALENDAR"),
        )
        .unwrap();
        let (page, doc) = load_current(&file, 1).unwrap();
        assert_eq!((page, doc.pages), (1, 2));
        assert!(matches!(doc.content, Content::Text(body) if body.contains("Two")));
        fs::write(&file, format!("{first}END:VCALENDAR")).unwrap();
        assert_eq!(load_current(&file, 1).unwrap().0, 0);
        fs::write(&file, first).unwrap();
        assert!(load_current(&file, 1).is_err());
        for ext in [
            "gpx", "kml", "obj", "stl", "ply", "npz", "npy", "ics", "ifb", "vcf", "vcard",
        ] {
            let name = format!("sample.{ext}");
            assert_eq!(
                artifact(&format!("sandbox:/mnt/data/{name}")).unwrap(),
                Path::new("/mnt/data").join(name)
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refresh_restarts_only_when_a_valid_document_lost_pages() {
        let dir = std::env::temp_dir().join(format!("codex-refresh-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("events.csv");
        fs::write(&file, "id,name\n1,changed\n").unwrap();
        let (index, doc) = load_current(&file, 2).unwrap();
        assert_eq!((index, doc.pages), (0, 1));
        assert!(matches!(doc.content, Content::Text(body) if body.contains("changed")));
        let damaged = dir.join("broken.zip");
        fs::write(&damaged, b"PK not a directory").unwrap();
        assert!(load_current(&damaged, 1).is_err());
        fs::write(&file, "id,label\n1,\"unfinished\n2,more\n").unwrap();
        assert!(load_current(&file, 2).is_err());
        let notebook = dir.join("broken.ipynb");
        fs::write(
            &notebook,
            r#"{"cells":[{"cell_type":"code","outputs":["private"]}]}"#,
        )
        .unwrap();
        assert!(load_current(&notebook, 0).is_err());
        assert!(load_current(&notebook, 1).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn source_pages_preserve_lines_and_bound_escaped_scalars() {
        let text = format!("a\n{}\n尾\u{202e}中\u{e0100}🦀\nlast", "x".repeat(71));
        assert_eq!(source_window(&text, 0, 10).unwrap().0, "a\nxxxxxxxx");
        assert_eq!(source_window("a\n123456789", 0, 10).unwrap().0, "a\n");
        for limit in 10..50 {
            let (_, pages) = source_window(&text, 0, limit).unwrap();
            let mut assembled = String::new();
            for index in 0..pages {
                let (slice, count) = source_window(&text, index, limit).unwrap();
                assert_eq!(count, pages);
                assert!(!slice.is_empty());
                assert!(visible_normalized(slice).len() <= limit);
                assembled.push_str(slice);
            }
            assert_eq!(assembled, text);
            assert_eq!(source_window(&text, pages, limit), None);
        }
        assert_eq!(source_window("", 0, 10), Some(("", 1)));
    }

    #[test]
    fn native_source_paging_survives_encoding_changes_and_shrinking_files() {
        let dir = std::env::temp_dir().join(format!("frost-source-pages-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("notes.txt");
        let text = format!("{}🦀", "a".repeat(TEXT_LIMIT - 3));
        let mut utf16 = vec![0xff, 0xfe];
        utf16.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        for (bytes, label) in [
            (text.as_bytes(), "Source · paged"),
            (utf16.as_slice(), "UTF-16 · paged"),
        ] {
            fs::write(&file, bytes).unwrap();
            let mut assembled = String::new();
            for index in 0..2 {
                let doc = load(&file, index).unwrap();
                assert_eq!(doc.pages, 2);
                assert_eq!(doc.label, label);
                let Content::Text(slice) = doc.content else {
                    panic!("expected text")
                };
                assert!(slice.len() <= TEXT_LIMIT);
                assembled.push_str(&slice);
            }
            assert_eq!(assembled, text);
            assert!(matches!(load(&file, 2), Err(e) if e == PAGE_MISSING));
        }
        // Both encodings end mid-scalar while a writer appends data.
        let incomplete = format!("{text}🦀");
        for bytes in [
            &incomplete.as_bytes()[..incomplete.len() - 1],
            &utf16[..utf16.len() - 2],
        ] {
            fs::write(&file, bytes).unwrap();
            let (index, doc) = load_current(&file, 1).unwrap();
            assert_eq!(index, 0);
            assert!(doc.label.ends_with(" · partial"));
            assert!(matches!(doc.content, Content::Text(s) if s.starts_with("aaa")));
        }
        fs::write(&file, "short\r\r\nend").unwrap();
        let (index, doc) = load_current(&file, 1).unwrap();
        assert_eq!(index, 0);
        assert_eq!(doc.pages, 1);
        assert_eq!(doc.label, "Source · escaped");
        assert!(matches!(doc.content, Content::Text(s) if s == "short\\u{d}\nend"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn protocol_rejects_partial_pixels_and_stale_pages() {
        assert!(decode(b"2 1 1 PDF\n1234", 1).is_some());
        for invalid in [
            b"2 1 1 PDF\n123".as_slice(),
            b"1 1 1 PDF\n1234",
            b"2 99999 1 PDF\n",
            b"2 0 0 T\n\xff",
        ] {
            assert!(decode(invalid, 1).is_none());
        }
    }

    #[test]
    fn desktop_launch_reports_exit_and_revalidates_on_the_worker() {
        use std::time::{Duration, Instant};
        let root = std::env::temp_dir().join(format!("codex-open-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let file = root.join("draft #1.txt");
        fs::write(&file, "text").unwrap();
        let run = |bin| {
            let request = OpenRequest::start(&file, Command::new(bin)).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(result) = request.poll() {
                    return result;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        assert_eq!(run("/usr/bin/true"), Ok(()));
        assert!(run("/usr/bin/false").unwrap_err().contains("default app"));
        fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink("/dev/null", &file).unwrap();
        assert!(run("/usr/bin/true").is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pinned_local_reader_never_follows_links_or_launchers() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("codex-doc-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let file = root.join("asset.txt");
        fs::write(&file, "line\r\n\u{202e}\x1b").unwrap();
        let doc = load(&file, 0).unwrap();
        let Content::Text(text) = doc.content else {
            panic!()
        };
        assert_eq!(text, "line\n\\u{202e}\\u{1b}");
        assert_ne!(doc.label, "Source");
        let alias = root.join("alias");
        symlink(&root, &alias).unwrap();
        for bad in [
            alias.clone(),
            alias.join("asset.txt"),
            root.clone(),
            PathBuf::from("relative"),
            PathBuf::from("/dev/null"),
        ] {
            assert!(regular(&bad).is_err(), "{bad:?}");
        }
        let launcher = root.join("test.desktop");
        fs::write(&launcher, "").unwrap();
        assert!(open_default(&launcher).is_err());
        fs::write(&file, vec![b'a'; SOURCE_LIMIT + 1]).unwrap();
        let doc = load(&file, 0).unwrap();
        assert_eq!(doc.label, "Source · partial");
        fs::write(&file, [0, 1, 2]).unwrap();
        assert!(load(&file, 0).unwrap().label.starts_with("Hex"));
        fs::remove_dir_all(&root).unwrap();
    }
}
