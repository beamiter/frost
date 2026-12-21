/// 链接检测和交互模块
use jterm_engine::WrapMargin;
use regex::Regex;
use std::path::{Path, PathBuf};

/// Hard cap on actionable highlights produced from one terminal row.
const MAX_LINKS_PER_LINE: usize = 64;

// Test-only accounting of the actual scan and URL-containment work. Each test
// opts in on its own thread, so concurrent parser tests cannot affect totals.
#[cfg(test)]
thread_local! {
    static LINK_WORK: std::cell::Cell<Option<(usize, usize)>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn record_link_work(bytes: usize, spans: usize) {
    LINK_WORK.with(|work| {
        if let Some((old_bytes, old_spans)) = work.get() {
            work.set(Some((old_bytes + bytes, old_spans + spans)));
        }
    });
}

/// Each regex pass emits non-overlapping matches in byte order. Count only
/// newly traversed UTF-8 prefixes, rather than rescanning from column zero.
#[derive(Default)]
struct CharOffsetCursor {
    byte: usize,
    column: usize,
}

impl CharOffsetCursor {
    fn advance(&mut self, line: &str, byte: usize) -> Option<usize> {
        let gap = line.get(self.byte..byte)?;
        #[cfg(test)]
        record_link_work(gap.len(), 0);
        self.column += gap.chars().count();
        self.byte = byte;
        Some(self.column)
    }
}

/// URL regex matches, including refused schemes, are ordered and disjoint.
/// Only the last span starting before the candidate can contain it.
fn contained_in_url(spans: &[(usize, usize)], start: usize, end: usize) -> bool {
    let after = spans.partition_point(|&(span_start, _)| {
        #[cfg(test)]
        record_link_work(0, 1);
        span_start <= start
    });
    after > 0 && end <= spans[after - 1].1
}

/// Preserve balanced URL parentheses while dropping only excess trailing closers.
/// Count once: rescanning the whole URL after each ')' made link refresh quadratic
/// for process-controlled output with a long run of closing parentheses.
fn trim_unbalanced_url_parentheses(url: &str) -> &str {
    if !url.ends_with(')') {
        return url;
    }
    let (opens, closes) = url.bytes().fold((0usize, 0usize), |(opens, closes), byte| {
        (
            opens + usize::from(byte == b'('),
            closes + usize::from(byte == b')'),
        )
    });
    let excess = closes.saturating_sub(opens);
    let trim = url
        .bytes()
        .rev()
        .take(excess)
        .take_while(|byte| *byte == b')')
        .count();
    &url[..url.len() - trim]
}

/// 链接类型
#[derive(Clone, Debug, Copy, PartialEq, Eq)]
pub enum LinkType {
    /// URL (http/https)
    Url,
    /// 本地文件路径
    FilePath,
    /// IP 地址
    IpAddress,
}

/// 单个链接的信息
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub(crate) group: Option<(usize, usize)>,
    pub(crate) location: Option<jterm_core::link::SourceLocation>,
    /// 链接所在行
    pub line: usize,
    /// 列起始位置
    pub col_start: usize,
    /// 列结束位置（不含）
    pub col_end: usize,
    /// 链接类型
    pub link_type: LinkType,
    /// 链接文本/URL
    pub text: String,
}

impl Link {
    pub(crate) fn same_reference(&self, other: &Self) -> bool {
        if let Some(group) = self.group {
            other.group == Some(group)
                && self.link_type == other.link_type
                && self.text == other.text
                && self.location == other.location
        } else {
            self == other
        }
    }

    pub(crate) fn selection_bounds(&self, links: &[Self]) -> ((usize, usize), (usize, usize)) {
        let mut start = (self.line, self.col_start);
        let mut end = (self.line, self.col_end - 1);
        for link in links.iter().filter(|link| self.same_reference(link)) {
            start = start.min((link.line, link.col_start));
            end = end.max((link.line, link.col_end - 1));
        }
        (start, end)
    }
}

/// Spans share a reference even when only one of its fragments was covered.
pub(crate) fn keep_uncovered(candidates: &mut Vec<Link>, authoritative: &[Link]) {
    if authoritative.is_empty() {
        return;
    }
    let mut covered = std::collections::HashSet::new();
    candidates.retain(|link| {
        let overlaps = authoritative.iter().any(|other| {
            other.line == link.line
                && other.col_start < link.col_end
                && link.col_start < other.col_end
        });
        if overlaps {
            covered.extend(link.group);
        }
        !overlaps
    });
    candidates.retain(|link| link.group.is_none_or(|group| !covered.contains(&group)));
}

pub(crate) fn keep_unblocked_file_rows(candidates: &mut Vec<Link>, blocked_rows: &[bool]) {
    if !blocked_rows.contains(&true) {
        return;
    }
    let blocked = |link: &Link| {
        link.link_type == LinkType::FilePath && blocked_rows.get(link.line) == Some(&true)
    };
    let groups: std::collections::HashSet<_> = candidates
        .iter()
        .filter(|link| blocked(link))
        .filter_map(|link| link.group)
        .collect();
    candidates.retain(|link| {
        !blocked(link)
            && (link.link_type != LinkType::FilePath
                || link.group.is_none_or(|group| !groups.contains(&group)))
    });
}

/// 链接检测配置
#[derive(Clone, Debug)]
pub struct LinkDetectionConfig {
    /// 是否检测 URL
    pub detect_urls: bool,
    /// 是否检测文件路径
    pub detect_file_paths: bool,
    /// 是否检测 IP 地址
    pub detect_ip_addresses: bool,
}

impl Default for LinkDetectionConfig {
    fn default() -> Self {
        Self {
            detect_urls: true,
            detect_file_paths: true,
            detect_ip_addresses: true,
        }
    }
}

/// 链接检测引擎
pub struct LinkDetector {
    config: LinkDetectionConfig,
    url_regex: Regex,
    ip_regex: Regex,
    file_path_regex: Regex,
}

impl LinkDetector {
    pub fn new(config: LinkDetectionConfig) -> Self {
        // Recognize common URL-shaped text first; `is_openable_url` below is
        // still the sole policy deciding which matches become actionable.
        // Parens are allowed in the body (e.g. Wikipedia `/wiki/Foo_(bar)`); an
        // unbalanced trailing `)` is trimmed in code below.
        let url_regex =
            Regex::new(r"[A-Za-z][A-Za-z0-9+.-]*://[^\s<>\[\]{}|\\^`]*[^\s<>\[\]{}|\\^`.,;:!?\-]")
                .unwrap();

        // IP 地址正则：x.x.x.x 格式
        let ip_regex = Regex::new(
            r"\b(?:(?:25[0-5]|2[0-4][0-9]|[01]?[0-9][0-9]?)\.){3}(?:25[0-5]|2[0-4][0-9]|[01]?[0-9][0-9]?)\b"
        ).unwrap();

        // File paths: absolute, ~/..., ./..., ../..., and the relative paths
        // commonly printed by compilers (`src/main.rs:42:7`). A colon is
        // excluded from the first relative component so URL schemes are not
        // reclassified as file paths.
        let file_path_regex = Regex::new(
            r"(?:^|\s)(?:(?:/|\./|\.\./|~/)[^\s<>\[\]{}|\\^`()]*|[^/:\s<>\[\]{}|\\^`()]+(?:/[^/\s<>\[\]{}|\\^`()]+)+|[\w.-]+\.[\w.:-]+)"
        ).unwrap();

        Self {
            config,
            url_regex,
            ip_regex,
            file_path_regex,
        }
    }

    fn at_link_cap(links: &[Link]) -> bool {
        links.len() >= MAX_LINKS_PER_LINE
    }

    /// 在单行文本中检测所有链接
    pub fn detect_links_in_line(&self, line: &str, line_idx: usize) -> Vec<Link> {
        let mut links = Vec::new();
        let mut url_spans = Vec::new();

        // Detect every URL-shaped span even when URL activation is disabled:
        // an IP/file-looking substring inside a refused scheme must never fall
        // back to a different link type.
        let mut offsets = CharOffsetCursor::default();
        for mat in self.url_regex.find_iter(line) {
            let url = trim_unbalanced_url_parentheses(mat.as_str());
            let Some(col_start) = offsets.advance(line, mat.start()) else {
                continue;
            };
            let Some(col_end) = offsets.advance(line, mat.start() + url.len()) else {
                continue;
            };
            if col_end < col_start {
                continue;
            }
            // Reserve the whole URL-shaped span even when policy rejects it.
            // Otherwise `https://user@192.0.2.1` could activate its inner IP.
            url_spans.push((col_start, col_end));
            if self.config.detect_urls && is_openable_url(url) {
                if Self::at_link_cap(&links) {
                    break;
                }
                links.push(Link {
                    group: None,
                    location: None,
                    line: line_idx,
                    col_start,
                    col_end,
                    link_type: LinkType::Url,
                    text: url.to_string(),
                });
            }
        }

        // 检测 IP 地址
        if self.config.detect_ip_addresses {
            let bytes = line.as_bytes();
            let mut offsets = CharOffsetCursor::default();
            for mat in self.ip_regex.find_iter(line) {
                // A four-component substring of a longer dotted sequence is
                // not an IPv4 address (for example a five-part version).
                if mat.start() > 0 && bytes[mat.start() - 1] == b'.' {
                    continue;
                }
                if bytes.get(mat.end()) == Some(&b'.')
                    && bytes.get(mat.end() + 1).is_some_and(|b| b.is_ascii_digit())
                {
                    continue;
                }
                if Self::at_link_cap(&links) {
                    break;
                }
                let Some(col_start) = offsets.advance(line, mat.start()) else {
                    continue;
                };
                let Some(col_end) = offsets.advance(line, mat.end()) else {
                    continue;
                };
                if col_end < col_start {
                    continue;
                }
                // 避免与 URL 重复
                if !contained_in_url(&url_spans, col_start, col_end)
                    && !links
                        .iter()
                        .any(|l| l.col_start <= col_start && col_end <= l.col_end)
                {
                    links.push(Link {
                        group: None,
                        location: None,
                        line: line_idx,
                        col_start,
                        col_end,
                        link_type: LinkType::IpAddress,
                        text: mat.as_str().to_string(),
                    });
                }
            }
        }

        // 检测文件路径
        if self.config.detect_file_paths {
            let mut offsets = CharOffsetCursor::default();
            for mat in self.file_path_regex.find_iter(line) {
                if Self::at_link_cap(&links) {
                    break;
                }
                let raw = mat.as_str();
                let matched_text = raw.trim().trim_end_matches([',', ';', '!', '?']);
                if matched_text.is_empty() {
                    continue;
                }
                // The regex captures a leading `^|\s` boundary; skip it so the
                // highlight columns cover only the path, not the preceding space.
                let lead_ws = raw.len() - raw.trim_start().len();
                let start_byte = mat.start() + lead_ws;
                let Some(col_start) = offsets.advance(line, start_byte) else {
                    continue;
                };
                let Some(col_end) = offsets.advance(line, start_byte + matched_text.len()) else {
                    continue;
                };
                if col_end < col_start {
                    continue;
                }

                // 避免与 URL 重复
                if !contained_in_url(&url_spans, col_start, col_end)
                    && !links
                        .iter()
                        .any(|l| l.col_start <= col_start && col_end <= l.col_end)
                    && Self::is_valid_file_path(matched_text)
                {
                    links.push(Link {
                        group: None,
                        location: None,
                        line: line_idx,
                        col_start,
                        col_end,
                        link_type: LinkType::FilePath,
                        text: matched_text.to_string(),
                    });
                }
            }
        }

        links
    }

    /// 判断文本是否为有效的文件路径
    fn is_valid_file_path(text: &str) -> bool {
        let trimmed = text.trim();

        if trimmed.is_empty() || matches!(trimmed, "/" | "//" | "./" | "../" | "~/") {
            return false;
        }

        if trimmed.starts_with("//")
            || trimmed.contains("://")
            || trimmed.chars().all(|ch| matches!(ch, '/' | '.'))
            || trimmed.chars().any(|character| {
                character.is_control()
                    || jterm_core::review_input::is_visual_spoofing_character(character)
            })
        {
            return false;
        }

        // Existing rooted/relative paths, plus a narrow bare-name preview set.
        trimmed.starts_with('/')
            || trimmed.starts_with("./")
            || trimmed.starts_with("../")
            || trimmed.starts_with("~/")
            || trimmed.contains('/')
            || strip_source_location(trimmed)
                .unwrap_or(trimmed)
                .rsplit_once('.')
                .is_some_and(|(stem, extension)| {
                    !stem.is_empty()
                        && ["tsx", "md", "png", "jpg", "jpeg"]
                            .iter()
                            .any(|allowed| extension.eq_ignore_ascii_case(allowed))
                })
    }

    /// 在整个网格中检测链接（带缓存）
    #[allow(dead_code)]
    pub fn detect_all_links(&self, grid: &crate::terminal::TerminalGrid) -> Vec<Link> {
        let mut all_links = Vec::new();

        for (line_idx, line) in grid.iter().enumerate() {
            let line_str: String = line.iter().map(|cell| cell.character).collect();
            let links = self.detect_links_in_line(&line_str, line_idx);
            all_links.extend(links);
        }

        all_links
    }

    fn detect_delimited_links<'a>(
        rows: impl Iterator<Item = &'a [crate::terminal::TerminalCell]>,
        soft_wraps: &[bool],
        wrap_margins: &[WrapMargin],
    ) -> (Vec<Link>, Vec<Link>) {
        let rows: Vec<_> = rows.collect();
        if !rows.iter().any(|row| {
            row.iter()
                .any(|cell| matches!(cell.character, '(' | '"' | '\'' | '`' | '「' | '“'))
        }) {
            return (Vec::new(), Vec::new());
        }
        let mut text_rows = Vec::with_capacity(rows.len());
        let mut columns = Vec::with_capacity(rows.len());
        for (index, row) in rows.iter().enumerate() {
            let mut text = String::new();
            let mut cells: Vec<(usize, usize, usize)> = Vec::new();
            let visible = row.len().saturating_sub(usize::from(
                wrap_margins.get(index) == Some(&WrapMargin::SyntheticGap),
            ));
            for (col, cell) in row.iter().take(visible).enumerate() {
                if cell.flags.wide_continuation() {
                    if let Some(last) = cells.last_mut() {
                        last.2 = col + 1;
                    }
                } else {
                    cells.push((text.len(), col, col + 1));
                    text.push(cell.character);
                }
            }
            let fills_width = row
                .iter()
                .rposition(|cell| !cell.flags.wide_continuation() && cell.character != ' ')
                .is_some_and(|column| {
                    column + 1 + usize::from(row[column].flags.wide())
                        >= row.len().saturating_sub(1)
                });
            text_rows.push((text, fills_width));
            columns.push(cells);
        }
        // A wide glyph may wrap early, leaving an indistinguishable padding
        // space at the previous edge. Never invent that byte in a target.
        let mut safe_wraps = soft_wraps.to_vec();
        if safe_wraps.len() == rows.len() {
            for row in 0..rows.len().saturating_sub(1) {
                if wrap_margins.get(row).copied().unwrap_or_default() == WrapMargin::Unknown
                    && rows[row].last().is_some_and(|cell| {
                        cell.character == ' ' && !cell.flags.wide_continuation()
                    })
                    && rows[row + 1].first().is_some_and(|cell| cell.flags.wide())
                {
                    safe_wraps[row] = false;
                }
            }
        }
        let rows: Vec<_> = text_rows
            .iter()
            .map(|(text, fills)| (text.as_str(), *fills))
            .collect();
        let explicit_rows: Vec<_> = rows.iter().map(|(text, _)| *text).collect();
        let explicit = jterm_core::link::detect_explicit_file_references_with_wrapping(
            &explicit_rows,
            soft_wraps,
        )
        .into_iter()
        .map(|reference| {
            let first = reference.spans[0].0;
            let last = reference.spans.last().unwrap().0;
            // Reserve the whole delimited region across an ambiguous early
            // wide wrap, so a shorter path inside it cannot activate.
            let ambiguous = reference.blocked
                || (first..last).any(|row| !safe_wraps.get(row).copied().unwrap_or(false));
            crate::delimited_reference::Reference {
                target: reference.target,
                location: reference.location,
                web: reference.web,
                ambiguous,
                spans: reference.spans,
            }
        });
        let mut links = Vec::new();
        let mut blocked = Vec::new();
        for reference in explicit.chain(crate::delimited_reference::detect(&rows, &safe_wraps)) {
            let first = reference.spans[0].0;
            let last = reference.spans.last().unwrap().0;
            let ambiguous = reference.ambiguous
                || (!reference.web
                    && (first..last)
                        .any(|row| wrap_margins.get(row) == Some(&WrapMargin::Resized)));
            let link_type = if reference.web {
                LinkType::Url
            } else {
                LinkType::FilePath
            };
            let (first, start) = &reference.spans[0];
            let first_cell = columns[*first].partition_point(|&(byte, _, _)| byte < start.start);
            let group =
                (reference.spans.len() > 1).then_some((*first, columns[*first][first_cell].1));
            for (line, span) in reference.spans {
                let cells = &columns[line];
                let start = cells.partition_point(|&(byte, _, _)| byte < span.start);
                let end = cells.partition_point(|&(byte, _, _)| byte < span.end);
                let output = if ambiguous { &mut blocked } else { &mut links };
                output.push(Link {
                    group,
                    location: reference.location,
                    line,
                    col_start: cells[start].1,
                    col_end: cells[end - 1].2,
                    link_type,
                    text: reference.target.clone(),
                });
            }
        }
        (links, blocked)
    }

    /// 在当前可视内容中检测链接，处理跨行换行的URL。
    #[allow(dead_code)]
    pub fn detect_links_in_visible_cells<'a>(
        &self,
        visible_cells: impl Into<crate::terminal::RowView<'a>>,
    ) -> Vec<Link> {
        self.detect_links_in_visible_cells_with_wrapping(visible_cells, &[])
    }

    /// 在当前可视内容中检测链接，支持传入row_wrapped标志以正确处理跨行链接。
    pub fn detect_links_in_visible_cells_with_wrapping<'a>(
        &self,
        visible_cells: impl Into<crate::terminal::RowView<'a>>,
        row_wrapped: &[bool],
    ) -> Vec<Link> {
        self.detect_links_in_visible_cells_with_wrap_margins(visible_cells, row_wrapped, &[])
    }

    pub fn detect_links_in_visible_cells_with_wrap_margins<'a>(
        &self,
        visible_cells: impl Into<crate::terminal::RowView<'a>>,
        row_wrapped: &[bool],
        wrap_margins: &[WrapMargin],
    ) -> Vec<Link> {
        let visible_cells = visible_cells.into();
        let mut all_links = Vec::new();
        let wraps_valid = row_wrapped.len() == visible_cells.len();
        let margins: Vec<_> = if wraps_valid && wrap_margins.len() == visible_cells.len() {
            wrap_margins
                .iter()
                .enumerate()
                .map(|(row, &margin)| {
                    if !row_wrapped[row] {
                        return WrapMargin::Unknown;
                    }
                    if margin == WrapMargin::Resized {
                        return margin;
                    }
                    if margin == WrapMargin::Unknown
                        || !visible_cells
                            .get(row + 1)
                            .and_then(|cells| cells.first())
                            .is_some_and(|cell| cell.flags.wide())
                    {
                        return WrapMargin::Unknown;
                    }
                    let last = visible_cells.get(row).and_then(|cells| cells.last());
                    match (margin, last) {
                        (WrapMargin::SyntheticGap, Some(cell))
                            if *cell == crate::terminal::TerminalCell::default() =>
                        {
                            margin
                        }
                        (WrapMargin::WrittenSpace, Some(cell)) if cell.is_written_space() => margin,
                        _ => WrapMargin::Unknown,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut text = String::new();
        // One entry per logical character, not per terminal cell. Its physical
        // extent includes any following wide-character continuation cells.
        let mut columns: Vec<(usize, usize)> = Vec::new();
        let mut rows: Vec<(usize, usize, usize)> = Vec::new();
        let mut resized_seams: Vec<std::ops::Range<usize>> = Vec::new();

        for (row, cells) in visible_cells.iter().enumerate() {
            let start = columns.len();
            let visible = cells.len().saturating_sub(usize::from(
                margins.get(row) == Some(&WrapMargin::SyntheticGap),
            ));
            for (col, cell) in cells.iter().take(visible).enumerate() {
                if cell.flags.wide_continuation() {
                    if columns.len() > start {
                        columns.last_mut().unwrap().1 = col + 1;
                    }
                    continue;
                }
                text.push(cell.character);
                columns.push((col, col + 1));
            }
            if margins.get(row) == Some(&WrapMargin::Resized) {
                let (trailing, leading) = jterm_core::link::resized_file_token_lengths(
                    &cells[..visible],
                    visible_cells.get(row + 1).unwrap_or_default(),
                );
                let end = columns.len();
                resized_seams.push(end - trailing..end + leading);
            }
            rows.push((row, start, columns.len()));
            // Missing/malformed metadata means separate physical lines. Ordinary
            // spaces remain text. Only a stamped synthetic edge is skipped.
            if wraps_valid && row_wrapped[row] && row + 1 < visible_cells.len() {
                continue;
            }
            for link in self.detect_links_in_line(&text, 0) {
                if link.link_type == LinkType::FilePath
                    && resized_seams
                        .iter()
                        .any(|seam| link.col_start < seam.end && seam.start < link.col_end)
                {
                    continue;
                }
                // Start at the first overlapping row instead of rescanning the
                // entire wrapped paragraph for every detected link.
                let first = rows.partition_point(|&(_, _, end)| end <= link.col_start);
                let (line, _, end) = rows[first];
                let group = (link.col_end > end).then(|| (line, columns[link.col_start].0));
                for &(line, start, end) in &rows[first..] {
                    if start >= link.col_end {
                        break;
                    }
                    let from = start.max(link.col_start);
                    let to = end.min(link.col_end);
                    if from < to {
                        all_links.push(Link {
                            group,
                            location: link.location,
                            line,
                            col_start: columns[from].0,
                            col_end: columns[to - 1].1,
                            link_type: link.link_type,
                            text: link.text.clone(),
                        });
                    }
                }
            }
            text.clear();
            columns.clear();
            rows.clear();
            resized_seams.clear();
        }
        let (delimited, blocked) =
            Self::detect_delimited_links(visible_cells.iter(), row_wrapped, &margins);
        keep_uncovered(&mut all_links, &blocked);
        keep_uncovered(&mut all_links, &delimited);
        all_links.extend(delimited.into_iter().filter(|link| match link.link_type {
            LinkType::Url => {
                self.config.detect_urls && jterm_core::link::is_openable_url(&link.text)
            }
            LinkType::FilePath => {
                self.config.detect_file_paths
                    && !jterm_core::review_input::contains_visual_spoofing(&link.text)
            }
            LinkType::IpAddress => false,
        }));
        all_links
    }
}

/// The one policy every clickable target must satisfy.
///
/// Shared with the whole jterm family as `jterm_core::link::is_openable_url`:
/// a link's text comes from the attached process, so a click is the terminal
/// acting on untrusted data. Only an absolute HTTP(S) URL with an authority
/// and no userinfo qualifies; whitespace, controls, backslashes, and visually
/// ambiguous characters are refused so the target reads as the origin it
/// resolves to.
pub(crate) fn is_openable_url(url: &str) -> bool {
    jterm_core::link::is_openable_url(url)
}

/// 打开链接
pub fn open_link(link: &Link, cwd: Option<&Path>) -> Result<(), Box<dyn std::error::Error>> {
    match link.link_type {
        LinkType::Url => {
            open_url(&link.text)?;
        }
        LinkType::FilePath => {
            open_file_path(&link.text, cwd)?;
        }
        LinkType::IpAddress => {
            // IP 地址可以用浏览器打开或显示 whois 信息
            open_url(&format!("http://{}", link.text))?;
        }
    }
    Ok(())
}

/// Absolute openers, in preference order, per platform.
///
/// A clicked link is terminal-controlled data, so the program that receives it
/// must not be chosen by a mutable `PATH`: a directory the user happened to
/// open, or an entry an unrelated install dropped in `~/.local/bin`, would
/// otherwise decide what a click runs.
#[cfg(target_os = "linux")]
const OPENER_CANDIDATES: &[&str] = &["/usr/bin/xdg-open", "/bin/xdg-open"];
#[cfg(target_os = "macos")]
const OPENER_CANDIDATES: &[&str] = &["/usr/bin/open"];
#[cfg(target_os = "windows")]
const OPENER_CANDIDATES: &[&str] = &[r"C:\Windows\explorer.exe"];

fn trusted_opener() -> Result<PathBuf, Box<dyn std::error::Error>> {
    for candidate in OPENER_CANDIDATES {
        let path = Path::new(candidate);
        let Ok(metadata) = std::fs::metadata(path) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let mode = metadata.permissions().mode();
            if mode & 0o111 == 0
                || mode & 0o022 != 0
                || (metadata.uid() == unsafe { libc::geteuid() } && mode & 0o200 != 0)
            {
                continue;
            }
        }
        return Ok(path.to_path_buf());
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "no trusted system opener is available",
    )
    .into())
}

/// Spawn the opener detached from this process's streams and reap it, so a
/// clicked link leaves neither a zombie nor a child holding our stdio.
fn spawn_opener(argv: &[&std::ffi::OsStr]) -> Result<(), Box<dyn std::error::Error>> {
    let mut child = std::process::Command::new(trusted_opener()?)
        .args(argv)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// 打开 URL（使用系统默认浏览器）
fn open_url(url: &str) -> Result<(), Box<dyn std::error::Error>> {
    if !is_openable_url(url) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "unsupported or unsafe URL",
        )
        .into());
    }
    spawn_opener(&[std::ffi::OsStr::new(url)])
}

/// 打开文件路径（使用系统默认应用）
fn open_file_path(path: &str, cwd: Option<&Path>) -> Result<(), Box<dyn std::error::Error>> {
    let expanded_path = resolve_existing_file_path(path, cwd)?;
    let args = file_opener_args(&expanded_path)?;
    let argv: Vec<&std::ffi::OsStr> = args.iter().map(|arg| arg.as_os_str()).collect();
    spawn_opener(&argv)
}

/// xdg-open has no `--` operand separator. An absolute path is already
/// option-safe and keeps relative names such as `-notes.txt` out of its option
/// parser. macOS `open` does accept `--`; preserve that platform's convention.
fn file_opener_args(path: &std::path::Path) -> std::io::Result<Vec<std::ffi::OsString>> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    #[cfg(target_os = "macos")]
    let args = vec![std::ffi::OsString::from("--"), absolute.into_os_string()];
    #[cfg(not(target_os = "macos"))]
    let args = vec![absolute.into_os_string()];
    Ok(args)
}

/// Expand a leading `~/` without invoking a shell.
fn expand_path(path: &str) -> PathBuf {
    if let Some(relative) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(relative);
        }
    }
    PathBuf::from(path)
}

/// Drop a conventional compiler/editor source location (`:line` or
/// `:line:column`) while leaving arbitrary colons alone.
fn strip_source_location(path: &str) -> Option<&str> {
    let (without_last, last) = path.rsplit_once(':')?;
    if last.is_empty() || !last.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if let Some((without_line, line)) = without_last.rsplit_once(':') {
        if !line.is_empty() && line.bytes().all(|byte| byte.is_ascii_digit()) {
            return Some(without_line);
        }
    }
    Some(without_last)
}

fn absolutize_file_path(path: PathBuf, cwd: Option<&Path>) -> PathBuf {
    if path.is_absolute() {
        path
    } else if let Some(cwd) = cwd {
        cwd.join(path)
    } else {
        path
    }
}

/// Resolve a link exactly as displayed first. If that path does not exist,
/// retry after removing a trailing source location. Relative paths are scoped
/// to the focused terminal's cwd instead of frost's launcher directory.
fn resolve_existing_file_path(
    path: &str,
    cwd: Option<&Path>,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    if path.chars().any(|character| {
        character.is_control() || jterm_core::review_input::is_visual_spoofing_character(character)
    }) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "file link contains unsafe formatting",
        )
        .into());
    }
    let exact = absolutize_file_path(expand_path(path), cwd);
    if exact.exists() {
        return Ok(exact);
    }
    if let Some(source_path) = strip_source_location(path) {
        let source = absolutize_file_path(expand_path(source_path), cwd);
        if source.exists() {
            return Ok(source);
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        format!("file link does not exist: {}", exact.display()),
    )
    .into())
}

#[cfg(test)]
mod tests {

    #[test]
    fn monotonic_link_columns_and_sorted_containment_match_legacy() {
        for text in ["", "ASCII paths", "界 e\u{301} İ ftp://192.0.2.1"] {
            let mut offsets = CharOffsetCursor::default();
            for byte in text
                .char_indices()
                .map(|(byte, _)| byte)
                .chain([text.len()])
            {
                for _ in 0..2 {
                    assert_eq!(
                        offsets.advance(text, byte),
                        Some(text[..byte].chars().count())
                    );
                }
            }
        }
        for spans in [vec![], vec![(0, 2)], vec![(1, 3), (3, 5), (7, 9)]] {
            for start in 0..12 {
                for end in start..12 {
                    assert_eq!(
                        contained_in_url(&spans, start, end),
                        spans.iter().any(|&(a, b)| a <= start && end <= b)
                    );
                }
            }
        }
    }

    #[test]
    fn parsed_refused_urls_have_bounded_scan_work() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let mut measured = Vec::new();
        for count in [512, 1024] {
            let input = "ftp://192.0.2.1 ".repeat(count);
            let mut terminal = crate::terminal::TerminalState::new(128, input.len() / 128 + 1);
            terminal.process_input(input.as_bytes());
            let viewport = terminal.get_projected_viewport(true);
            assert!(viewport.row_wrapped()[0]);
            LINK_WORK.with(|work| work.set(Some((0, 0))));
            let links = detector.detect_links_in_visible_cells_with_wrapping(
                viewport.row_view(),
                viewport.row_wrapped(),
            );
            let (bytes, spans) = LINK_WORK.with(|work| work.replace(None).unwrap());
            assert!(
                links.is_empty(),
                "refused schemes must not expose inner IPs"
            );
            println!(
                "LINK_WORK count={count} input_bytes={} prefix_bytes={bytes} span_checks={spans}",
                input.len()
            );
            measured.push((count, input.len(), bytes, spans));
        }
        for (count, input_bytes, bytes, spans) in measured {
            assert!(
                bytes <= input_bytes * 4,
                "prefix scan budget exceeded: {bytes} for {count}"
            );
            assert!(
                spans <= count * 12,
                "containment budget exceeded: {spans} for {count}"
            );
        }
    }

    #[test]
    fn parsed_version_components_are_not_ip_links() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        for text in ["1.2.3.4.5", "x.1.2.3.4", "界 1.2.3.4.5"] {
            for width in [80, 8] {
                let (cells, wraps) = parsed_link_cells(text, width);
                let links = detector.detect_links_in_visible_cells_with_wrapping(&cells, &wraps);
                assert!(links.is_empty(), "{text:?} width={width}: {links:?}");
            }
        }
    }

    #[test]
    fn parsed_real_ip_punctuation_and_wrapped_columns_are_preserved() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let (cells, wraps) = parsed_link_cells("界 192.0.2.1.", 80);
        let expected = vec![Link {
            group: None,
            location: None,
            line: 0,
            col_start: 3,
            col_end: 12,
            link_type: LinkType::IpAddress,
            text: "192.0.2.1".into(),
        }];
        for metadata in [&wraps[..], &[][..], &[true][..]] {
            assert_eq!(
                detector.detect_links_in_visible_cells_with_wrapping(&cells, metadata),
                expected
            );
        }
        let (cells, wraps) = parsed_link_cells("界 192.0.2.1.", 8);
        assert_eq!(
            detector.detect_links_in_visible_cells_with_wrapping(&cells, &wraps),
            vec![
                Link {
                    group: Some((0, 3)),
                    location: None,
                    line: 0,
                    col_start: 3,
                    col_end: 8,
                    link_type: LinkType::IpAddress,
                    text: "192.0.2.1".into()
                },
                Link {
                    group: Some((0, 3)),
                    location: None,
                    line: 1,
                    col_start: 0,
                    col_end: 4,
                    link_type: LinkType::IpAddress,
                    text: "192.0.2.1".into()
                },
            ]
        );
    }

    use super::*;

    fn parsed_link_cells(
        text: &str,
        cols: usize,
    ) -> (Vec<Vec<crate::terminal::TerminalCell>>, Vec<bool>) {
        let mut terminal = crate::terminal::TerminalState::new(cols, 3);
        terminal.process_input(text.as_bytes());
        let viewport = terminal.get_projected_viewport(true);
        (viewport.cells().to_vec(), viewport.row_wrapped().to_vec())
    }

    #[test]
    fn parsed_visible_links_keep_the_actionable_link_cap() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let input = "https://e.co/x ".repeat(65);
        let (cells, wraps) = parsed_link_cells(&input, 1024);
        for metadata in [&wraps[..], &[][..]] {
            let links = detector.detect_links_in_visible_cells_with_wrapping(&cells, metadata);
            assert_eq!(links.len(), MAX_LINKS_PER_LINE);
            assert!(links.iter().all(|link| link.text == "https://e.co/x"));
        }
    }

    #[test]
    fn parsed_wide_links_keep_targets_and_physical_columns() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        for (text, target, start, end, kind) in [
            (
                "https://example.com/界x",
                "https://example.com/界x",
                0,
                23,
                LinkType::Url,
            ),
            (
                "https://example.com/界",
                "https://example.com/界",
                0,
                22,
                LinkType::Url,
            ),
            ("/tmp/界x", "/tmp/界x", 0, 8, LinkType::FilePath),
            (
                "界 https://example.com/x",
                "https://example.com/x",
                3,
                24,
                LinkType::Url,
            ),
        ] {
            let (cells, wraps) = parsed_link_cells(text, 80);
            assert!(cells[0].iter().any(|cell| cell.flags.wide_continuation()));
            let expected = vec![Link {
                group: None,
                location: None,
                line: 0,
                col_start: start,
                col_end: end,
                link_type: kind,
                text: target.into(),
            }];
            for metadata in [&wraps[..], &[][..], &[true][..]] {
                assert_eq!(
                    detector.detect_links_in_visible_cells_with_wrapping(&cells, metadata),
                    expected,
                    "input {text:?}, wrap metadata {metadata:?}",
                );
            }
        }
    }

    #[test]
    fn wrapped_file_preserves_spaces_through_selection_and_activation() {
        let root = std::env::temp_dir().join(format!("frost-wrap-target-{}", std::process::id()));
        std::fs::create_dir_all(root.join("reports")).unwrap();
        std::fs::write(root.join("reports/a-  b.md"), "intended file").unwrap();
        std::fs::write(root.join("reports/a-b.md"), "wrong file").unwrap();
        let input = "(reports/a-  b.md)";
        let (cells, wraps) = parsed_link_cells(input, 12);
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let links = detector.detect_links_in_visible_cells_with_wrapping(&cells, &wraps);
        assert!(!links.is_empty());
        assert!(
            links.iter().all(|link| link.text == "reports/a-  b.md"),
            "{links:?}"
        );
        let mut terminal = crate::terminal::TerminalState::new(12, 3);
        terminal.process_input(input.as_bytes());
        let viewport = terminal.get_projected_viewport(false);
        terminal.select_link_in_projection(&viewport, &links[0], &links);
        assert_eq!(
            terminal.copy_selection().as_deref(),
            Some("reports/a-  b.md")
        );
        let loaded = crate::file_preview::load(&links[0].text, &root).unwrap();
        assert!(
            matches!(loaded.content, crate::file_preview::Content::Text(ref text) if text == "intended file")
        );
        for metadata in [&[][..], &[false, false, false][..]] {
            assert!(detector
                .detect_links_in_visible_cells_with_wrapping(&cells, metadata)
                .is_empty());
        }
        let (hard_cells, hard_wraps) = parsed_link_cells("(reports/a-\r\n  b.md)", 12);
        assert!(detector
            .detect_links_in_visible_cells_with_wrapping(&hard_cells, &hard_wraps)
            .is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn quoted_targets_replace_partial_file_links_in_terminal_cells() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        for (text, expected) in [
            ("`./docs/中 文.md:3:2`", Some("./docs/中 文.md:3:2")),
            ("打开「编号 记录.md:3:4」预览", Some("编号 记录.md:3:4")),
            ("(/tmp/O'Brien.rs:2:3)", Some("/tmp/O'Brien.rs:2:3")),
            ("\"./docs/one\\ two.md\"", None),
        ] {
            let (cells, wraps) = parsed_link_cells(text, 80);
            let links = detector.detect_links_in_visible_cells_with_wrapping(&cells, &wraps);
            let targets: Vec<_> = links.iter().map(|link| link.text.as_str()).collect();
            assert_eq!(targets, expected.into_iter().collect::<Vec<_>>(), "{text}");
        }
    }

    #[test]
    fn ambiguous_file_groups_block_unsupported_and_padded_fragments() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        for input in [
            "(reports/a-\r\n  sub/file.bin)",
            "(reports/a-\r\n  sub/file.md )",
            "(reports/a-\r\n  sub/file.md)",
        ] {
            let (cells, wraps) = parsed_link_cells(input, 80);
            assert!(
                detector
                    .detect_links_in_visible_cells_with_wrapping(&cells, &wraps)
                    .is_empty(),
                "{input}"
            );
        }
    }

    #[test]
    fn hard_break_at_full_width_cjk_does_not_guess_a_file_target() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let (cells, wraps) = parsed_link_cells("(/tmp/中文\r\n报告.md)", 10);
        assert!(detector
            .detect_links_in_visible_cells_with_wrapping(&cells, &wraps)
            .is_empty());
    }

    #[test]
    fn early_wide_wrap_padding_cannot_become_a_target_space() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        // The wide glyph cannot fit at column 11; terminal padding is not a
        // literal space in the emitted path. Without provenance, block both.
        for input in [
            "(reports/a-界.md)",
            "(reports/a- 界.md)",
            "\"reports/a-界.md\"",
            "\"reports/a- 界.md\"",
            "(https://x.test/界/path)",
        ] {
            let width = if input.contains("https") { 17 } else { 12 };
            let (cells, wraps) = parsed_link_cells(input, width);
            assert!(wraps.iter().any(|wrapped| *wrapped));
            assert!(
                detector
                    .detect_links_in_visible_cells_with_wrapping(&cells, &wraps)
                    .is_empty(),
                "{input}"
            );
        }
    }

    #[test]
    fn consecutive_wide_glyphs_keep_exact_markdown_path_across_wrap() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let path = "./docs/中文 手册.md";
        let input = format!("[x](<{path}>)");
        let (cells, wraps) = parsed_link_cells(&input, 19);
        assert!(wraps[0]);
        assert!(cells[0][18].flags.wide_continuation());
        assert!(cells[1][0].flags.wide());
        let links = detector.detect_links_in_visible_cells_with_wrapping(&cells, &wraps);
        assert_eq!(links.len(), 2);
        for (link, (line, start, end)) in links.iter().zip([(0, 5, 19), (1, 0, 5)]) {
            assert_eq!(link.text, path);
            assert_eq!(
                (link.line, link.col_start, link.col_end),
                (line, start, end)
            );
        }

        let (cells, wraps) = parsed_link_cells(&input, 17);
        assert!(wraps[0]);
        assert_eq!(cells[0][16].character, ' ');
        assert!(!cells[0][16].flags.wide_continuation());
        assert!(detector
            .detect_links_in_visible_cells_with_wrapping(&cells, &wraps)
            .is_empty());
    }

    #[test]
    fn a_certified_edge_space_and_gap_resolve_different_files() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        for (path, expected) in [
            ("./docs/中文手册.md", WrapMargin::SyntheticGap),
            ("./docs/中文 手册.md", WrapMargin::WrittenSpace),
        ] {
            let mut terminal = crate::terminal::TerminalState::new(17, 3);
            terminal.process_input(format!("\x1b[2J\x1b[H[x](<{path}>)").as_bytes());
            let viewport = terminal.get_projected_viewport(true);
            assert_eq!(viewport.wrap_margins()[0], expected);
            let links = detector.detect_links_in_visible_cells_with_wrap_margins(
                viewport.row_view(),
                viewport.row_wrapped(),
                viewport.wrap_margins(),
            );
            assert_eq!(links.len(), 2);
            assert!(links.iter().all(|link| link.text == path));
            assert_eq!(
                links[0].col_end,
                16 + usize::from(expected == WrapMargin::WrittenSpace)
            );
            assert!(detector
                .detect_links_in_visible_cells_with_wrapping(
                    viewport.row_view(),
                    viewport.row_wrapped(),
                )
                .is_empty());
        }
    }

    #[test]
    fn alternate_resize_cannot_offer_changed_path_or_its_bare_fragments() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        for (prefix, tail, target) in [
            ("a.md `./docs/ABCD", "ef.md` b.md", "./docs/ABCDef.md"),
            ("a.md ./docs/ABCDE", "f.md b.md", "./docs/ABCDEf.md"),
        ] {
            let old_cols = prefix.len();
            for (cols, pending) in [
                (old_cols, true),
                (old_cols - 2, true),
                (old_cols + 2, true),
                (old_cols - 2, false),
                (old_cols + 2, false),
            ] {
                let mut terminal = crate::terminal::TerminalState::new(old_cols, 4);
                terminal.process_input(b"\x1b[?1049h\x1b[2J\x1b[H");
                terminal.process_input(prefix.as_bytes());
                if pending {
                    terminal.on_resize(cols, 3);
                }
                terminal.process_input(tail.as_bytes());
                if !pending {
                    terminal.on_resize(cols, 4);
                }
                let view = terminal.get_projected_viewport(true);
                assert!(
                    view.row_wrapped()[0],
                    "{prefix} at {cols}, pending={pending}"
                );
                assert_eq!(
                    view.wrap_margins()[0] == WrapMargin::Resized,
                    cols != old_cols,
                );
                let links = detector.detect_links_in_visible_cells_with_wrap_margins(
                    view.row_view(),
                    view.row_wrapped(),
                    view.wrap_margins(),
                );
                assert!(links.iter().any(|link| link.text == "a.md"), "{links:?}");
                assert!(links.iter().any(|link| link.text == "b.md"), "{links:?}");
                let path: Vec<_> = links
                    .iter()
                    .filter(|link| link.text != "a.md" && link.text != "b.md")
                    .collect();
                if cols == old_cols {
                    assert_eq!(path.len(), 2, "{links:?}");
                    assert!(path.iter().all(|link| link.text == target), "{links:?}");
                } else {
                    assert!(path.is_empty(), "{links:?}");
                }
            }
        }
    }

    #[test]
    fn archived_wraps_keep_exact_targets_and_block_uncertain_or_cropped_fragments() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        for (path, expected, edited) in [
            ("./docs/中文手册.md", WrapMargin::SyntheticGap, false),
            ("./docs/中文 手册.md", WrapMargin::WrittenSpace, false),
            ("./docs/A中手册.md", WrapMargin::Unknown, false),
            ("./docs/中文手册.md", WrapMargin::Unknown, true),
        ] {
            let mut terminal = crate::terminal::TerminalState::new(17, 8);
            terminal.process_input(b"\x1b[2J\x1b[H");
            if edited {
                terminal.process_input(b"\x1b[1;17H\x1b[X\x1b[H");
            }
            terminal.process_input(format!("[x](<{path}>)\r\nbare.md").as_bytes());
            for _ in 0..16 {
                terminal.process_input(b"\r\nretained output");
            }
            let oldest = terminal.scrollback.len();
            assert!(oldest >= 3);
            terminal.set_scroll_offset(oldest);

            let links_in = |viewport: &crate::terminal::ProjectedViewport| {
                let mut links = detector.detect_links_in_visible_cells_with_wrap_margins(
                    viewport.row_view(),
                    viewport.row_wrapped(),
                    viewport.wrap_margins(),
                );
                keep_unblocked_file_rows(&mut links, viewport.blocked_file_rows());
                links
            };
            let view = terminal.get_projected_viewport(true);
            assert!(view.row_wrapped()[0]);
            assert_eq!(view.wrap_margins()[0], expected);
            let links = links_in(&view);
            assert!(links.iter().any(|link| link.text == "bare.md"));
            assert_eq!(
                links.iter().filter(|link| link.text == path).count(),
                if edited { 0 } else { 2 },
            );
            assert!(links
                .iter()
                .all(|link| link.text != "手册.md" && link.text != "册.md"));
            let origin = view.view_to_raw(crate::terminal::ViewportCell { row: 0, col: 16 });
            assert_eq!(
                origin.is_some(),
                !edited && expected != WrapMargin::SyntheticGap
            );

            terminal.set_scroll_offset(oldest - 1);
            let clipped = terminal.get_projected_viewport(true);
            assert!(clipped.blocked_file_rows()[0]);
            let links = links_in(&clipped);
            assert!(links
                .iter()
                .all(|link| link.text != "手册.md" && link.text != "册.md" && link.text != path));

            if edited {
                terminal.on_resize(30, 8);
                terminal.set_scroll_offset(oldest);
                let remapped = terminal.get_projected_viewport(true);
                // The uncertain source seam can move inside one displayed row.
                assert!(remapped.blocked_file_rows()[0]);
                assert!(links_in(&remapped).iter().all(|link| link.text != path));
            }
        }
    }

    #[test]
    fn rejected_delimited_targets_never_fall_back_to_fragments() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        for (input, width) in [
            ("(https://x.test/a b)", 80),
            ("(reports/a-  sub/file.bin)", 12),
            ("(reports/a-  sub/file.md )", 12),
        ] {
            let (cells, wraps) = parsed_link_cells(input, width);
            assert!(
                detector
                    .detect_links_in_visible_cells_with_wrapping(&cells, &wraps)
                    .is_empty(),
                "{input}"
            );
        }
        let (cells, wraps) = parsed_link_cells("(https://example.org/safe)", 80);
        let links = detector.detect_links_in_visible_cells_with_wrapping(&cells, &wraps);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].text, "https://example.org/safe");
    }

    #[test]
    fn delimited_web_targets_never_guess_across_hard_lines() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        for input in [
            "(https://trusted.example-\r\n attacker.test/path)",
            "(https://trusted.example-\r\nattacker.test/path)",
        ] {
            let (cells, wraps) = parsed_link_cells(input, 80);
            assert!(
                detector
                    .detect_links_in_visible_cells_with_wrapping(&cells, &wraps)
                    .is_empty(),
                "{input}"
            );
        }
    }

    #[test]
    fn delimited_soft_wrapped_web_target_copies_exactly() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let target = "https://example.org/界面/path";
        let input = format!("({target})");
        let (cells, wraps) = parsed_link_cells(&input, 18);
        let links = detector.detect_links_in_visible_cells_with_wrapping(&cells, &wraps);
        assert!(!links.is_empty());
        assert!(links.iter().all(|link| link.text == target));
        let mut terminal = crate::terminal::TerminalState::new(18, 3);
        terminal.process_input(input.as_bytes());
        let viewport = terminal.get_projected_viewport(false);
        terminal.select_link_in_projection(&viewport, &links[0], &links);
        assert_eq!(terminal.copy_selection().as_deref(), Some(target));
        for metadata in [&[][..], &[false][..]] {
            assert!(detector
                .detect_links_in_visible_cells_with_wrapping(&cells, metadata)
                .is_empty());
        }
        let (cells, wraps) = parsed_link_cells("(https://x.test/a b)", 18);
        assert!(detector
            .detect_links_in_visible_cells_with_wrapping(&cells, &wraps)
            .is_empty());
    }

    #[test]
    fn rejected_wrapped_authority_does_not_open_its_first_fragment() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let (cells, wraps) =
            parsed_link_cells("(https://safe.example-\r\n@other.example/path)", 80);
        assert!(detector
            .detect_links_in_visible_cells_with_wrapping(&cells, &wraps)
            .is_empty());
    }

    #[test]
    fn codex_hard_wrapped_file_target_is_not_rewritten() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let (cells, wraps) = parsed_link_cells(
            "路线图 (/tmp/中 文/PMG-SOTA-\r\n    roadmap.canvas.tsx) · (reports/接触 优化.md)",
            80,
        );
        let links = detector.detect_links_in_visible_cells_with_wrapping(&cells, &wraps);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].text, "reports/接触 优化.md");
    }

    #[test]
    fn parsed_wide_links_split_wrapped_cells_without_joining_real_spaces() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let target = "https://example.com/界x";
        // The wide glyph fills the first row exactly; its continuation is a
        // cell, not a space in the target. Each physical segment keeps the URL.
        let (cells, wraps) = parsed_link_cells(target, 22);
        assert!(wraps[0]);
        assert!(cells[0][21].flags.wide_continuation());
        let links = detector.detect_links_in_visible_cells_with_wrapping(&cells, &wraps);
        assert_eq!(
            links,
            vec![
                Link {
                    group: Some((0, 0)),
                    location: None,
                    line: 0,
                    col_start: 0,
                    col_end: 22,
                    link_type: LinkType::Url,
                    text: target.into()
                },
                Link {
                    group: Some((0, 0)),
                    location: None,
                    line: 1,
                    col_start: 0,
                    col_end: 1,
                    link_type: LinkType::Url,
                    text: target.into()
                },
            ]
        );
        let fallback = detector.detect_links_in_visible_cells_with_wrapping(&cells, &[true]);
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].text, "https://example.com/界");
        assert_eq!(fallback[0].col_end, 22);

        // Ordinary internal and trailing spaces are never trimmed away to
        // manufacture a target across a soft wrap or explicit newline.
        for (input, width) in [
            ("https://example.com/界 x", 80),
            ("https://example.com/界 x", 23),
            ("https://example.com/界 \r\nx", 23),
        ] {
            let (cells, wraps) = parsed_link_cells(input, width);
            let links = detector.detect_links_in_visible_cells_with_wrapping(&cells, &wraps);
            assert_eq!(links.len(), 1, "{input:?}");
            assert_eq!(links[0].text, "https://example.com/界");
            assert_eq!(
                (links[0].line, links[0].col_start, links[0].col_end),
                (0, 0, 22)
            );
        }
    }

    #[test]
    fn parenthesis_trimming_matches_legacy_for_all_short_inputs() {
        fn legacy(mut url: &str) -> &str {
            while url.ends_with(')') && url.matches(')').count() > url.matches('(').count() {
                url = &url[..url.len() - 1];
            }
            url
        }
        // Include multi-byte text so byte trimming never splits a codepoint.
        let alphabet = ['(', ')', '雪', 'a'];
        for len in 0..=8 {
            for mut encoded in 0..4usize.pow(len) {
                let mut input = String::from("https://example.com/");
                for _ in 0..len {
                    input.push(alphabet[encoded % 4]);
                    encoded /= 4;
                }
                assert_eq!(trim_unbalanced_url_parentheses(&input), legacy(&input));
            }
        }
    }

    #[test]
    fn long_trailing_parentheses_keep_the_balanced_url_and_columns() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let target = "https://example.com/wiki/Foo_(雪)";
        let line = format!("雪 {target}{}", ")".repeat(100_000));
        let links = detector.detect_links_in_line(&line, 7);
        assert_eq!(
            links,
            vec![Link {
                group: None,
                location: None,
                line: 7,
                col_start: 2,
                col_end: 2 + target.chars().count(),
                link_type: LinkType::Url,
                text: target.into(),
            }]
        );
    }

    #[test]
    fn wrapped_unicode_rows_keep_exact_link_cells_and_logical_boundaries() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let rows = ["雪 https://", "example.com/", "Foo_(雪)))", "192.0.2.1"];
        let cells: Vec<Vec<crate::terminal::TerminalCell>> = rows
            .iter()
            .map(|row| {
                row.chars()
                    .map(|character| crate::terminal::TerminalCell {
                        character,
                        ..Default::default()
                    })
                    .collect()
            })
            .collect();
        let links = detector
            .detect_links_in_visible_cells_with_wrapping(&cells, &[true, true, false, false]);
        let target = "https://example.com/Foo_(雪)";
        assert_eq!(
            links,
            vec![
                Link {
                    group: Some((0, 2)),
                    location: None,
                    line: 0,
                    col_start: 2,
                    col_end: 10,
                    link_type: LinkType::Url,
                    text: target.into()
                },
                Link {
                    group: Some((0, 2)),
                    location: None,
                    line: 1,
                    col_start: 0,
                    col_end: 12,
                    link_type: LinkType::Url,
                    text: target.into()
                },
                Link {
                    group: Some((0, 2)),
                    location: None,
                    line: 2,
                    col_start: 0,
                    col_end: 7,
                    link_type: LinkType::Url,
                    text: target.into()
                },
                Link {
                    group: None,
                    location: None,
                    line: 3,
                    col_start: 0,
                    col_end: 9,
                    link_type: LinkType::IpAddress,
                    text: "192.0.2.1".into()
                },
            ]
        );
        // An incomplete wrap map must retain the existing per-row fallback.
        assert_eq!(
            detector.detect_links_in_visible_cells_with_wrapping(&cells, &[true]),
            detector.detect_links_in_visible_cells(&cells),
        );
    }

    #[test]
    fn file_opener_uses_an_absolute_option_safe_operand() {
        let args = file_opener_args(std::path::Path::new("-notes.txt")).unwrap();
        let expected = std::env::current_dir().unwrap().join("-notes.txt");
        #[cfg(target_os = "macos")]
        assert_eq!(
            args,
            [std::ffi::OsString::from("--"), expected.into_os_string()]
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(args, [expected.into_os_string()]);
    }

    #[test]
    fn file_opener_keeps_absolute_paths_as_one_exact_operand() {
        let path = std::env::temp_dir().join("file with spaces;$(not-a-command).txt");
        let args = file_opener_args(&path).unwrap();
        assert_eq!(args.last().unwrap(), path.as_os_str());
        #[cfg(target_os = "linux")]
        assert_eq!(args.len(), 1, "xdg-open rejects a separate -- operand");
    }

    #[cfg(unix)]
    #[test]
    fn file_opener_preserves_non_utf8_path_bytes() {
        use std::os::unix::ffi::OsStringExt;
        let path =
            std::env::temp_dir().join(std::ffi::OsString::from_vec(b"notes-\xff.txt".to_vec()));
        assert_eq!(
            file_opener_args(&path).unwrap().last().unwrap(),
            path.as_os_str()
        );
    }

    #[test]
    fn test_url_detection() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let line = "Visit https://example.com for more info";
        let links = detector.detect_links_in_line(line, 0);

        assert_eq!(links.len(), 1);
        assert_eq!(links[0].link_type, LinkType::Url);
        assert_eq!(links[0].text, "https://example.com");
    }

    #[test]
    fn test_ip_detection() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let line = "Server at 192.168.1.1 is down";
        let links = detector.detect_links_in_line(line, 0);

        assert!(links.iter().any(|l| l.link_type == LinkType::IpAddress));
    }

    #[test]
    fn test_file_path_detection() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let line = "Check /etc/hosts file";
        let links = detector.detect_links_in_line(line, 0);

        assert!(links.iter().any(|l| l.link_type == LinkType::FilePath));
    }

    #[test]
    fn file_path_detection_skips_visual_spoofing() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let links = detector.detect_links_in_line("Check /tmp/\u{202e}hidden.rs later", 0);
        assert!(
            !links
                .iter()
                .any(|link| link.link_type == LinkType::FilePath),
            "bidi file paths must not become clickable"
        );
        let zwsp = detector.detect_links_in_line("open src/\u{200b}main.rs", 0);
        assert!(!zwsp.iter().any(|link| link.link_type == LinkType::FilePath));
        let safe = detector.detect_links_in_line("Check /etc/hosts file", 0);
        assert!(safe.iter().any(|link| link.link_type == LinkType::FilePath));
    }

    #[test]
    fn detects_relative_and_home_file_paths_without_reclassifying_urls() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let line = "at src/main.rs:42:7 and ~/notes/todo.md; see https://example.com/a/b";
        let links = detector.detect_links_in_line(line, 0);
        let files: Vec<&str> = links
            .iter()
            .filter(|link| link.link_type == LinkType::FilePath)
            .map(|link| link.text.as_str())
            .collect();

        assert_eq!(files, ["src/main.rs:42:7", "~/notes/todo.md"]);
        assert_eq!(
            links
                .iter()
                .filter(|link| link.link_type == LinkType::Url)
                .count(),
            1
        );
    }

    #[test]
    fn source_locations_resolve_against_the_terminal_cwd() {
        let unique = format!(
            "frost-link-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock should be after the Unix epoch")
                .as_nanos()
        );
        let root = std::env::temp_dir().join(unique);
        let source_dir = root.join("src");
        std::fs::create_dir_all(&source_dir).expect("create test source directory");
        let source = source_dir.join("main.rs");
        std::fs::write(&source, "fn main() {}\n").expect("write test source");

        let resolved = resolve_existing_file_path("src/main.rs:42:7", Some(&root))
            .expect("source location should resolve");
        assert_eq!(resolved, source);
        assert_eq!(strip_source_location("notes:today"), None);
        assert_eq!(strip_source_location("src/main.rs:42"), Some("src/main.rs"));

        std::fs::remove_dir_all(root).expect("remove test directory");
    }

    #[test]
    fn file_links_with_visual_spoofing_are_not_opened() {
        let unique = format!(
            "frost-link-spoof-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock should be after the Unix epoch")
                .as_nanos()
        );
        let root = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&root).expect("create test directory");
        let spoofed = root.join("ok\u{202e}hidden.rs");
        std::fs::write(&spoofed, "fn main() {}\n").expect("write spoofed name");
        let err = resolve_existing_file_path(spoofed.to_str().expect("utf-8"), None)
            .expect_err("spoofed file names must not open");
        assert_eq!(
            err.downcast_ref::<std::io::Error>()
                .expect("io error")
                .kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert!(resolve_existing_file_path("src/\u{200b}main.rs", Some(&root)).is_err());
        std::fs::remove_dir_all(root).expect("remove test directory");
    }

    #[test]
    fn test_comment_slashes_are_not_file_paths() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let line = "// Selection rule:";
        let links = detector.detect_links_in_line(line, 0);

        assert!(!links.iter().any(|l| l.link_type == LinkType::FilePath));
    }

    #[test]
    fn test_link_detection_config() {
        let config = LinkDetectionConfig {
            detect_urls: false,
            ..LinkDetectionConfig::default()
        };

        let detector = LinkDetector::new(config);
        let line = "Visit https://192.0.2.1/a for more info";
        let links = detector.detect_links_in_line(line, 0);

        assert!(!links.iter().any(|l| l.link_type == LinkType::Url));
        assert!(links.is_empty(), "inner IP must not bypass URL policy");
    }

    #[test]
    fn unsafe_url_shapes_never_fall_back_to_inner_ip_links() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        for text in [
            "ftp://192.0.2.1/archive",
            "https://user:token@192.0.2.1/private",
            "file://192.0.2.1/etc/passwd",
        ] {
            assert!(
                detector.detect_links_in_line(text, 0).is_empty(),
                "unsafe enclosing URL became actionable: {text}"
            );
        }
    }

    #[test]
    fn openable_url_policy_is_applied_during_detection_and_opening() {
        assert!(is_openable_url("https://example.com/a?b=c#d"));
        assert!(is_openable_url("HTTP://example.com"));
        assert!(!is_openable_url("ftp://example.com/archive"));
        assert!(!is_openable_url("https://user@example.com/private"));
        assert!(!is_openable_url("https://example.com/line\nbreak"));
        assert!(!is_openable_url("https://example.com\\evil"));

        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let links = detector
            .detect_links_in_line("ok https://example.com bad ftp://example.com/archive", 0);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].text, "https://example.com");
    }

    #[test]
    fn mid_codepoint_offsets_are_skipped_instead_of_panicking() {
        assert_eq!(CharOffsetCursor::default().advance("雪", 1), None);
        assert_eq!(CharOffsetCursor::default().advance("雪", 3), Some(1));
        assert_eq!(CharOffsetCursor::default().advance("雪", 99), None);
        assert_eq!(CharOffsetCursor::default().advance("ok", 0), Some(0));
    }

    #[test]
    fn one_row_keeps_at_most_sixty_four_actionable_links() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let line = (0..80)
            .map(|i| format!("https://example.com/{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let links = detector.detect_links_in_line(&line, 0);
        assert_eq!(links.len(), MAX_LINKS_PER_LINE);
        assert!(links.iter().all(|link| link.link_type == LinkType::Url));
    }
}

#[cfg(test)]
mod local_preview_links {
    use super::*;
    #[test]
    fn bare_preview_extensions_match_loader_case_policy() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let links =
            detector.detect_links_in_line("图 PHOTO.PNG IMG_001.JpEg 文档.MD 界面.TSX:4:2", 0);
        assert_eq!(
            links
                .iter()
                .map(|link| link.text.as_str())
                .collect::<Vec<_>>(),
            ["PHOTO.PNG", "IMG_001.JpEg", "文档.MD", "界面.TSX:4:2"]
        );
        assert_eq!(links[0].col_start, 2);
        assert!(links
            .iter()
            .all(|link| link.link_type == LinkType::FilePath));
        assert!(detector
            .detect_links_in_line("PHOTO.PNG.exe app.TSX:bad http://example.org/PHOTO.PNG", 0)
            .iter()
            .all(|link| link.link_type != LinkType::FilePath));
    }

    #[test]
    fn bare_preview_names_and_source_locations_preserve_unicode_columns() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let links = detector.detect_links_in_line("中 app.tsx:4:2 note.md image.png", 0);
        assert_eq!(links.len(), 3);
        assert_eq!(links[0].text, "app.tsx:4:2");
        assert_eq!(links[0].col_start, 2);
        assert!(links.iter().all(|l| l.link_type == LinkType::FilePath));
        assert!(detector
            .detect_links_in_line("app.tsx.exe app.tsx:bad", 0)
            .is_empty());
    }
    #[test]
    fn sandbox_scheme_does_not_become_a_partial_plain_file_link() {
        let detector = LinkDetector::new(LinkDetectionConfig::default());
        let links = detector.detect_links_in_line(
            "图片 sandbox:/mnt/data/plot.jpg 和 sandbox:/mnt/data/report.md",
            0,
        );
        assert!(links.is_empty(), "{links:?}");
    }
}
