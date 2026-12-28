use crate::search::FindMove;
use std::fmt;

const MATCH_LIMIT: usize = 4096;
pub(crate) const QUERY_LIMIT: usize = 256;
const REGEX_SIZE_LIMIT: usize = 2 * 1024 * 1024;
// A regex iterator may inspect the whole remaining line on each match,
// e.g. `.*missing|.` on long generated lines. Charge the worst-case suffix
// before each search, including zero-width matches that aren't retained.
const REGEX_SCAN_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Occurrence {
    /// One-based source line and UTF-8 byte offsets within that line.
    pub line: usize,
    pub start: usize,
    pub end: usize,
}

#[derive(Default)]
pub(crate) struct SourceMatches {
    hits: Vec<Occurrence>,
    line_count: usize,
    unsafe_line: bool,
    unsafe_hit: bool,
    current: Option<usize>,
    truncated: bool,
    scan_limited: bool,
    error: Option<String>,
}

fn is_word_char(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphanumeric() || c == '_';
    }
    if c.is_alphanumeric() {
        return true;
    }
    // Preserve alphanumerics (including superscripts) and recognize
    // Unicode marks, join controls and connector punctuation too.
    static WORD: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\A\w\z").expect("valid word class"));
    WORD.is_match(c.encode_utf8(&mut [0; 4]))
}

impl SourceMatches {
    #[cfg(test)]
    fn update(&mut self, source: &str, query: &str, match_case: bool) {
        self.update_with_options(source, query, match_case, false);
    }

    #[cfg(test)]
    fn update_with_options(
        &mut self,
        source: &str,
        query: &str,
        match_case: bool,
        whole_word: bool,
    ) {
        self.index(source, query, match_case, whole_word, false);
    }

    #[cfg(test)]
    fn index(
        &mut self,
        source: &str,
        query: &str,
        match_case: bool,
        whole_word: bool,
        use_regex: bool,
    ) {
        self.index_from(source, 1, query, match_case, whole_word, use_regex);
    }

    pub fn missing_range() -> Self {
        Self {
            error: Some("Range no longer available. Uncheck it to search the file.".into()),
            ..Self::default()
        }
    }

    /// Scan just the requested slice. Absolute source rows are needed for
    /// navigation, highlighting, copying and retaining an active hit on reload.
    pub fn index_from(
        &mut self,
        source: &str,
        first_line: usize,
        query: &str,
        match_case: bool,
        whole_word: bool,
        use_regex: bool,
    ) {
        let previous = self.active();
        self.hits.clear();
        self.line_count = 0;
        self.unsafe_line = false;
        self.unsafe_hit = false;
        self.clear_active();
        self.truncated = false;
        self.scan_limited = false;
        self.error = None;
        if query.is_empty() {
            return;
        }
        if query.chars().nth(QUERY_LIMIT).is_some() {
            self.error = Some(format!("Find accepts up to {QUERY_LIMIT} characters."));
            return;
        }
        if query.contains(['\n', '\u{fffd}']) {
            self.error = Some("Enter a single line without control characters.".into());
            return;
        }
        if use_regex {
            let pattern = crate::search::compile_search_regex(query, whole_word, |expr| {
                regex::RegexBuilder::new(expr)
                    .case_insensitive(!match_case)
                    .size_limit(REGEX_SIZE_LIMIT)
                    .dfa_size_limit(REGEX_SIZE_LIMIT)
                    .build()
            });
            match pattern {
                Ok(pattern) => self.index_regex(source, first_line, &pattern),
                Err(regex::Error::CompiledTooBig(_)) => {
                    self.error = Some("Regex exceeds the 2 MiB compiler limit.".into());
                }
                Err(error) => {
                    let detail = crate::review_text::safe_regex_error(error);
                    let summary = crate::review_text::find_error_summary(&detail);
                    self.error = Some(if summary == "Invalid regex" {
                        summary.into()
                    } else {
                        format!("Invalid regex · {summary}")
                    });
                }
            }
        } else {
            self.index_literal(source, first_line, query, match_case, whole_word);
        }
        self.current = previous.and_then(|hit| self.hits.binary_search(&hit).ok());
    }

    fn index_regex(&mut self, source: &str, first_line: usize, pattern: &regex::Regex) {
        let mut budget = REGEX_SCAN_LIMIT;
        for (row, line) in source.lines().enumerate() {
            if line.is_empty() {
                continue;
            }
            let mut candidates = pattern.find_iter(line);
            let mut remaining = line.len();
            while remaining != 0 {
                let Some(next) = budget.checked_sub(remaining) else {
                    self.scan_limited = true;
                    return;
                };
                budget = next;
                let Some(hit) = candidates.next() else {
                    break;
                };
                remaining = line.len() - hit.end();
                // Like terminal Find, don't navigate to invisible positions.
                if hit.is_empty() {
                    continue;
                }
                if self.hits.len() == MATCH_LIMIT {
                    self.truncated = true;
                    return;
                }
                self.record_hit(
                    line,
                    Occurrence {
                        line: first_line + row,
                        start: hit.start(),
                        end: hit.end(),
                    },
                );
            }
        }
    }

    fn index_literal(
        &mut self,
        source: &str,
        first_line: usize,
        query: &str,
        match_case: bool,
        whole_word: bool,
    ) {
        let check_left = whole_word && query.chars().next().is_some_and(is_word_char);
        let check_right = whole_word && query.chars().next_back().is_some_and(is_word_char);
        let can_overlap = (check_left || check_right) && !query.chars().all(is_word_char);
        // Keep the literal fast path for plain searches and unbroken words.
        // For phrases, reject partial words inside the matcher so repeated
        // overlaps do not restart a long literal search at every position.
        let mut literal = regex::escape(query);
        if can_overlap && check_left {
            literal.insert_str(0, r"\b{start-half}");
        }
        if can_overlap && check_right {
            literal.push_str(r"\b{end-half}");
        }
        let Ok(pattern) = regex::RegexBuilder::new(&literal)
            .case_insensitive(!match_case)
            .build()
        else {
            return;
        };
        // Unicode simple folding keeps scalar count, but not UTF-8 byte
        // lengths (e.g. K and k). Reject only provably shorter lines.
        let min_bytes = if match_case {
            query.len()
        } else {
            query.chars().count()
        };
        'source: for (row, line) in source.lines().enumerate() {
            if line.len() < min_bytes {
                continue;
            }
            let mut base = 0;
            let mut candidates = pattern.find_iter(line);
            while let Some(hit) = candidates.next() {
                let start = base + hit.start();
                let end = base + hit.end();
                let left_blocked =
                    check_left && line[..start].chars().next_back().is_some_and(is_word_char);
                let right_blocked =
                    check_right && line[end..].chars().next().is_some_and(is_word_char);
                if left_blocked || right_blocked {
                    // Some numbers (e.g. ²) are not in regex's word class.
                    // "²foo.foo.foo" can still match at the second "foo".
                    if can_overlap {
                        base = line.ceil_char_boundary(start + 1);
                        candidates = pattern.find_iter(&line[base..]);
                    }
                    continue;
                }
                if self.hits.len() == MATCH_LIMIT {
                    self.truncated = true;
                    break 'source;
                }
                self.record_hit(
                    line,
                    Occurrence {
                        line: first_line + row,
                        start,
                        end,
                    },
                );
            }
        }
    }

    fn record_hit(&mut self, text: &str, hit: Occurrence) {
        // Hits arrive in source order. Check each matching line only once,
        // never on redraw. The line excludes LF/CRLF, but keeps source tabs.
        if self.hits.last().is_none_or(|last| last.line != hit.line) {
            self.line_count += 1;
            self.unsafe_line |= crate::review_text::message_is_unsafe(text);
        }
        // The matched substring can be safe even when its surrounding
        // line cannot be copied. Only inspect it if a line failed validation.
        if self.unsafe_line && !self.unsafe_hit {
            self.unsafe_hit = crate::review_text::message_is_unsafe(&text[hit.start..hit.end]);
        }
        self.hits.push(hit);
    }

    pub fn copyable_line_count(&self) -> Result<usize, &'static str> {
        if self.scan_limited || self.truncated {
            Err("Narrow the search to copy all matching lines.")
        } else if self.unsafe_line {
            Err("A matching line contains unsafe characters.")
        } else if self.error.is_some() || self.hits.is_empty() {
            Err("No matching lines to copy.")
        } else {
            Ok(self.line_count)
        }
    }

    pub fn copyable_hits(&self) -> Result<&[Occurrence], &'static str> {
        if self.scan_limited || self.truncated {
            Err("Narrow the search to copy all matches.")
        } else if self.unsafe_hit {
            Err("A match contains unsafe characters.")
        } else if self.error.is_some() || self.hits.is_empty() {
            Err("No matches to copy.")
        } else {
            Ok(&self.hits)
        }
    }

    pub fn matching_lines(&self) -> impl Iterator<Item = usize> + '_ {
        self.hits
            .chunk_by(|a, b| a.line == b.line)
            .map(|group| group[0].line)
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn hits(&self, line: Option<usize>) -> &[Occurrence] {
        let Some(line) = line else {
            return &self.hits;
        };
        let start = self.hits.partition_point(|hit| hit.line < line);
        let end = self.hits.partition_point(|hit| hit.line <= line);
        &self.hits[start..end]
    }

    pub fn active(&self) -> Option<Occurrence> {
        self.current.map(|index| self.hits[index])
    }

    pub fn clear_active(&mut self) {
        self.current = None;
    }

    pub fn is_empty(&self) -> bool {
        self.hits.is_empty()
    }

    /// Numbers refer to occurrences in the current index, not source lines.
    /// A partial scan still exposes all its indexed matches for navigation.
    pub fn select_number(&mut self, number: usize) -> Option<Occurrence> {
        let index = number.checked_sub(1)?;
        let hit = *self.hits.get(index)?;
        self.current = Some(index);
        Some(hit)
    }

    /// Row moves always land on the first occurrence of a line. Before
    /// navigation begins they start at the first/last indexed line. The
    /// occurrence anchor is reserved for ordinary Find steps (F3).
    pub fn navigate(
        &mut self,
        movement: FindMove,
        anchor: Option<(usize, Option<usize>)>,
    ) -> Option<Occurrence> {
        use FindMove::*;
        let count = self.hits.len();
        let last = count.checked_sub(1)?;
        let index = match movement {
            Previous | Next => return self.step(anchor, movement == Previous),
            First => 0,
            Last => last,
            PreviousRow | NextRow if self.current.is_some() && self.line_count == 1 => {
                return self.active();
            }
            NextRow => self.active().map_or(0, |current| {
                self.hits.partition_point(|hit| hit.line <= current.line) % count
            }),
            PreviousRow => {
                let end = self.active().map_or(count, |current| {
                    self.hits.partition_point(|hit| hit.line < current.line)
                });
                let target = self.hits[end.checked_sub(1).unwrap_or(last)].line;
                self.hits.partition_point(|hit| hit.line < target)
            }
        };
        self.current = Some(index);
        self.active()
    }

    /// The first step starts at a one-based line and optional zero-based
    /// UTF-8 byte offset. A hit containing that character counts in either
    /// direction. Once active, navigation always advances from the hit.
    fn step(
        &mut self,
        anchor: Option<(usize, Option<usize>)>,
        previous: bool,
    ) -> Option<Occurrence> {
        let count = self.hits.len();
        if count == 0 {
            return None;
        }
        let index = match (self.current, previous) {
            (Some(index), true) => index.checked_sub(1).unwrap_or(count - 1),
            (Some(index), false) => (index + 1) % count,
            (None, true) => anchor
                .map_or(count, |(line, byte)| {
                    let cursor = (line, byte.unwrap_or(usize::MAX));
                    self.hits
                        .partition_point(|hit| (hit.line, hit.start) <= cursor)
                })
                .checked_sub(1)
                .unwrap_or(count - 1),
            (None, false) => {
                anchor.map_or(0, |(line, byte)| {
                    let cursor = (line, byte.unwrap_or(0));
                    self.hits
                        .partition_point(|hit| (hit.line, hit.end) <= cursor)
                }) % count
            }
        };
        self.current = Some(index);
        self.active()
    }

    pub fn status(&self) -> String {
        let count = self.hits.len();
        let suffix = if self.truncated { "+" } else { "" };
        let mut status = match (self.current, count) {
            (Some(index), _) if self.line_count < count => format!("{}/{count}{suffix}", index + 1),
            (_, 0) => "No matches".into(),
            (Some(index), _) => format!("Match {} of {count}{suffix}", index + 1),
            (None, 1) => "1 match".into(),
            (None, _) => format!("{count}{suffix} matches"),
        };
        if self.line_count < count {
            let lines = if self.line_count == 1 {
                "line"
            } else {
                "lines"
            };
            status.push_str(&format!(" · {} {lines}", self.line_count));
        }
        if self.scan_limited {
            format!("Partial scan · {status}")
        } else {
            status
        }
    }
}

#[allow(dead_code)]
pub(crate) fn match_background(active: bool) -> [u8; 3] {
    match_background_themed(active, false)
}

#[allow(dead_code)]
pub(crate) fn match_background_themed(active: bool, light: bool) -> [u8; 3] {
    match (active, light) {
        (true, false) => [248, 169, 47],
        (false, false) => [246, 216, 126],
        (true, true) => [245, 158, 11],
        (false, true) => [253, 224, 130],
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum ImageZoom {
    #[default]
    Fit,
    Percent(u16),
}

impl ImageZoom {
    pub const OPTIONS: [Self; 9] = [
        Self::Fit,
        Self::Percent(25),
        Self::Percent(50),
        Self::Percent(75),
        Self::Percent(100),
        Self::Percent(125),
        Self::Percent(150),
        Self::Percent(200),
        Self::Percent(400),
    ];

    pub fn scale(self) -> Option<f32> {
        match self {
            Self::Fit => None,
            Self::Percent(percent) => Some(f32::from(percent) / 100.0),
        }
    }

    #[allow(dead_code)]
    pub fn index(self) -> usize {
        Self::OPTIONS
            .iter()
            .position(|option| *option == self)
            .unwrap_or(0)
    }

    pub fn zoom_in(self) -> Self {
        match self {
            Self::Fit => Self::Percent(100),
            Self::Percent(current) => Self::OPTIONS
                .iter()
                .copied()
                .find(|opt| matches!(opt, Self::Percent(p) if *p > current))
                .unwrap_or(Self::Percent(400)),
        }
    }

    pub fn zoom_out(self) -> Self {
        match self {
            Self::Fit => Self::Percent(75),
            Self::Percent(current) => Self::OPTIONS
                .iter()
                .rev()
                .copied()
                .find(|opt| matches!(opt, Self::Percent(p) if *p < current))
                .unwrap_or(Self::Fit),
        }
    }

    #[allow(dead_code)]
    pub fn toggle_fit_actual(self) -> Self {
        match self {
            Self::Fit => Self::Percent(100),
            Self::Percent(_) => Self::Fit,
        }
    }

    #[allow(dead_code)]
    pub fn is_pixelated(self) -> bool {
        matches!(self, Self::Percent(p) if p >= 200)
    }
}

impl fmt::Display for ImageZoom {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fit => out.write_str("Fit image"),
            Self::Percent(100) => out.write_str("100% (actual size)"),
            Self::Percent(percent) => write!(out, "{percent}%"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_search_indexes_literal_unicode_occurrences_by_byte_range() {
        let mut matches = SourceMatches::default();
        let source = "Σ [word] σ [WORD]\r\n雪 [Word]\r\n";
        matches.update(source, "[word]", true);
        assert_eq!(matches.status(), "1 match");
        matches.update(source, "[word]", false);
        let first = Occurrence {
            line: 1,
            start: 3,
            end: 9,
        };
        let second = Occurrence {
            line: 1,
            start: 13,
            end: 19,
        };
        let third = Occurrence {
            line: 2,
            start: 4,
            end: 10,
        };
        assert_eq!(matches.hits(Some(1)), &[first, second]);
        assert_eq!(matches.step(None, false), Some(first));
        assert_eq!(matches.step(Some((1, None)), false), Some(second));
        assert_eq!(matches.step(None, false), Some(third));
        assert_eq!(matches.step(None, false), Some(first));
        assert_eq!(matches.step(None, true), Some(third));
        matches.update(source, "[word]", false);
        assert_eq!(matches.active(), Some(third));
        assert_eq!(matches.status(), "3/3 · 2 lines");
        matches.clear_active();
        assert_eq!(matches.step(Some((1, None)), true), Some(second));
        matches.update(source, "σ", false);
        assert_eq!(matches.hits(None).len(), 2);
        assert_eq!(matches.active(), None);
    }

    #[test]
    fn row_navigation_starts_at_edges_and_wraps_to_line_starts() {
        use FindMove::*;
        let mut matches = SourceMatches::default();
        matches.index_from("x x\n\n雪x\n x x", 7, "x", true, false, true);
        assert_eq!(matches.status(), "5 matches · 3 lines");
        for (movement, line, byte) in [
            (PreviousRow, 10, 1),
            (PreviousRow, 9, 3),
            (PreviousRow, 7, 0),
            (Next, 7, 2),
            (PreviousRow, 10, 1),
            (Last, 10, 3),
            (NextRow, 7, 0),
            (NextRow, 9, 3),
            (First, 7, 0),
        ] {
            let hit = matches.navigate(movement, None).unwrap();
            assert_eq!((hit.line, hit.start), (line, byte), "{movement:?}");
        }
        matches.clear_active();
        assert_eq!(matches.navigate(NextRow, None).unwrap().line, 7);
        assert_eq!(matches.status(), "1/5 · 3 lines");
    }

    #[test]
    fn row_motion_keeps_the_only_matching_lines_active_hit_and_respects_limits() {
        use FindMove::*;
        let mut matches = SourceMatches::default();
        matches.update("start\nxx\nend", "x", true);
        let expected = matches.navigate(Last, None).unwrap();
        assert_eq!((expected.line, expected.start), (2, 1));
        for motion in [NextRow, PreviousRow] {
            assert_eq!(matches.navigate(motion, None), Some(expected));
        }
        assert_eq!(matches.status(), "2/2 · 1 line");
        matches.update(&"x\n".repeat(MATCH_LIMIT + 3), "x", true);
        assert_eq!(matches.navigate(Last, None).unwrap().line, MATCH_LIMIT);
        assert_eq!(matches.navigate(NextRow, None).unwrap().line, 1);
        assert!(matches.copyable_line_count().is_err());
        matches.index("xy", "[", true, false, true);
        for motion in [First, Last, NextRow, PreviousRow] {
            assert_eq!(matches.navigate(motion, None), None);
        }
    }

    #[test]
    fn initial_column_navigation_crosses_lines_and_wraps_at_both_ends() {
        let mut matches = SourceMatches::default();
        matches.update(" x x \n x x ", "x", true);
        for (row, offset, previous, expected) in [
            (1, 0, true, (2, 3)),
            (1, 4, false, (2, 1)),
            (2, 0, true, (1, 3)),
            (2, 4, false, (1, 1)),
            (1, 2, true, (1, 1)),
            (1, 2, false, (1, 3)),
        ] {
            matches.clear_active();
            let hit = matches.step(Some((row, Some(offset))), previous).unwrap();
            assert_eq!((hit.line, hit.start), expected);
        }
    }

    #[test]
    fn whole_word_search_respects_identifier_boundaries() {
        let mut matches = SourceMatches::default();
        let source = "cat catalog _cat cat-1";
        matches.update_with_options(source, "cat", true, false);
        assert_eq!(matches.hits(None).len(), 4);
        matches.update_with_options(source, "cat", true, true);
        assert_eq!(matches.hits(None).len(), 2);
        assert_eq!(matches.hits(None)[0].start, 0);
        assert_eq!(matches.hits(None)[1].start, 17);
    }

    #[test]
    fn whole_word_rejection_does_not_hide_an_overlapping_phrase() {
        let source = "first\r\n超测试 测试 测试\r\nxFOO foo Foo\n";
        let mut matches = SourceMatches::default();
        for (query, line, start, end) in [("测试 测试", 2, 10, 23), ("foo foo", 3, 5, 12)] {
            matches.update_with_options(source, query, false, true);
            let hit = Occurrence { line, start, end };
            assert_eq!(matches.hits(None), &[hit]);
            assert_eq!(matches.step(None, false), Some(hit));
            assert_eq!(matches.step(None, true), Some(hit));
        }
    }

    fn positions(matches: &SourceMatches) -> Vec<(usize, usize, usize)> {
        matches
            .hits(None)
            .iter()
            .map(|hit| (hit.line, hit.start, hit.end))
            .collect()
    }

    #[test]
    fn unicode_whole_words_respect_combining_marks_and_literal_punctuation() {
        let mut matches = SourceMatches::default();
        let source = "cafe\u{301} cafe cafe\u{203f}name cafe\u{301}ine\nmain.rs main.rsx data.rs";
        matches.update_with_options(source, "cafe", true, true);
        assert_eq!(positions(&matches), [(1, 7, 11)]);
        matches.update_with_options(source, "cafe\u{301}", true, true);
        assert_eq!(positions(&matches), [(1, 0, 6)]);
        matches.update_with_options(source, ".rs", true, true);
        assert_eq!(positions(&matches), [(2, 4, 7), (2, 21, 24)]);
    }

    #[test]
    fn repeated_phrase_rejections_preserve_the_last_whole_word() {
        let mut matches = SourceMatches::default();
        let query = "x a".repeat(32);
        let prefix = "x a".repeat(4096);
        let source = format!("{prefix} {query}");
        matches.update_with_options(&source, &query, true, true);
        assert_eq!(positions(&matches), [(1, prefix.len() + 1, source.len())]);
    }

    #[test]
    fn whole_words_still_treat_superscript_numbers_as_identifier_characters() {
        let mut matches = SourceMatches::default();
        matches.update_with_options("²foo.foo.foo", "foo.foo", true, true);
        assert_eq!(positions(&matches), [(1, 6, 13)]);
        matches.update_with_options("e² e ½e", "e", true, true);
        assert_eq!(positions(&matches), [(1, 4, 5)]);
        matches.update_with_options("e² e ½e", "²", true, true);
        assert!(matches.is_empty());
    }

    #[test]
    fn source_scan_preserves_short_folded_hits_utf8_offsets_and_crlf_boundaries() {
        let mut matches = SourceMatches::default();
        let text = "Ω\r\n🌳x\rx\r\n\r\nx\r";
        matches.update(text, "x", true);
        assert_eq!(positions(&matches), [(2, 4, 5), (2, 6, 7), (4, 0, 1)]);
        matches.update(text, "\r", true);
        assert_eq!(positions(&matches), [(2, 5, 6), (4, 1, 2)]);
        matches.update(text, "x\r\n", true);
        assert!(matches.is_empty());
        matches.update_with_options("k\r\nK\nK", "K", false, true);
        assert_eq!(positions(&matches), [(1, 0, 1), (2, 0, 1), (3, 0, 3)]);
        let long = format!("{}雪 Needle", "junk\r\n".repeat(100_000));
        matches.update(&long, "needle", false);
        assert_eq!(positions(&matches), [(100_001, 4, 10)]);
    }

    #[test]
    fn broad_search_reports_the_retained_match_limit() {
        let mut matches = SourceMatches::default();
        matches.update(&"a".repeat(MATCH_LIMIT + 1), "a", true);
        assert_eq!(matches.hits(None).len(), MATCH_LIMIT);
        assert_eq!(matches.status(), format!("{MATCH_LIMIT}+ matches · 1 line"));
        assert_eq!(matches.step(None, true).unwrap().end, MATCH_LIMIT);
        matches.update("a", "", true);
        assert!(matches.is_empty());
        assert_eq!(matches.step(None, false), None);
    }

    #[test]
    fn regex_anchors_use_source_lines_and_offsets_keep_unicode_boundaries() {
        let mut m = SourceMatches::default();
        let content = "雪-10\r\nΣ-20\r\nσ-30\n\n雪-AB";
        m.index(content, r"^(雪|σ)-\d+$", true, false, true);
        assert_eq!(positions(&m), [(1, 0, 6), (3, 0, 5)]);
        m.index(content, r"^(雪|σ)-\d+$", false, false, true);
        assert_eq!(positions(&m), [(1, 0, 6), (2, 0, 5), (3, 0, 5)]);
        assert_eq!(m.step(Some((2, Some(3))), true).unwrap().line, 2);
        assert_eq!(m.step(None, false).unwrap().line, 3);
        assert_eq!(m.step(None, false).unwrap().line, 1);
        m.index(content, r"(?s)10.*20", true, false, true);
        assert!(m.is_empty());
        assert!(m.active().is_none());
        assert!(m.error().is_none());
    }

    #[test]
    fn regex_whole_words_retry_alternatives_and_skip_empty_positions() {
        let mut m = SourceMatches::default();
        let source = "errors error err\u{301} err\n";
        for query in ["err|error", "(?x)err|error # no partial words"] {
            m.index(source, query, true, true, true);
            assert_eq!(positions(&m), [(1, 7, 12), (1, 19, 22)]);
        }
        m.index("雪x\r\n\nx\n", r"^|x|$", true, false, true);
        assert_eq!(positions(&m), [(1, 3, 4)]);
        m.index("雪x\n", r"\b|$", true, false, true);
        assert!(m.is_empty());
        assert!(m.error().is_none());
        assert_eq!(m.step(None, true), None);
    }

    #[test]
    fn invalid_or_over_budget_regex_never_navigates_old_or_clipped_hits() {
        let mut m = SourceMatches::default();
        for bad in [
            "[",
            "err)|(?:or",
            r"\w{100000}",
            "a\u{fffd}b",
            &"a".repeat(QUERY_LIMIT + 1),
        ] {
            m.index("a [", "a", true, true, true);
            assert!(m.step(None, true).is_some());
            m.index("a [", bad, true, true, true);
            assert!(m.is_empty());
            assert!(m.active().is_none());
            assert!(m.error().is_some(), "{bad}");
            assert!(m.step(None, false).is_none());
        }
        m.index("a [", "[", true, false, false);
        assert!(m.error().is_none());
        assert_eq!(positions(&m), [(1, 2, 3)]);
        m.index("a [", "", true, true, true);
        assert!(m.error().is_none());
        assert!(m.is_empty());
    }

    #[test]
    fn matching_lines_are_copyable_only_for_complete_indexes() {
        let mut m = SourceMatches::default();
        let exact = "x x\r\n".repeat(MATCH_LIMIT / 2);
        m.update(&exact, "x", true);
        assert_eq!(m.copyable_line_count(), Ok(MATCH_LIMIT / 2));
        assert!(m.matching_lines().eq(1..=MATCH_LIMIT / 2));
        m.update(&format!("{exact}x"), "x", true);
        assert!(m.copyable_line_count().is_err());
        m.update("a\nx\tx\nx\n", "x", true);
        assert_eq!(m.copyable_line_count(), Ok(2));
        assert!(m.matching_lines().eq([2, 3]));
        for unsafe_row in ["x\rhidden", "x\u{202e}", "x\u{fffd}", "x\x1b"] {
            m.update(unsafe_row, "x", true);
            assert!(m.copyable_line_count().is_err());
        }
    }

    #[test]
    fn regex_bounds_both_match_count_and_repeated_long_suffix_scans() {
        let mut m = SourceMatches::default();
        m.index(&"a".repeat(MATCH_LIMIT + 1), ".", true, false, true);
        assert_eq!(m.status(), format!("{MATCH_LIMIT}+ matches · 1 line"));
        let row = "a".repeat(64 * 1024);
        m.index(&row, ".", true, false, true);
        assert!(m.status().starts_with("Partial scan"));
        assert!((1..MATCH_LIMIT).contains(&m.hits.len()));
        assert_eq!(m.step(None, true).unwrap().end, m.hits.len());
        m.index(&row, "a+$", true, false, true);
        assert_eq!(positions(&m), [(1, 0, row.len())]);
        assert_eq!(m.status(), "1 match");
        m.index(&row, r"\B", true, false, true);
        assert!(m.is_empty());
        assert!(m.status().starts_with("Partial scan"));
    }

    #[test]
    fn image_zoom_steps_and_toggles_cleanly() {
        assert_eq!(ImageZoom::Fit.zoom_in(), ImageZoom::Percent(100));
        assert_eq!(ImageZoom::Fit.zoom_out(), ImageZoom::Percent(75));
        assert_eq!(ImageZoom::Percent(25).zoom_out(), ImageZoom::Fit);
        assert_eq!(ImageZoom::Percent(400).zoom_in(), ImageZoom::Percent(400));
        assert_eq!(ImageZoom::Fit.toggle_fit_actual(), ImageZoom::Percent(100));
        assert_eq!(ImageZoom::Percent(150).toggle_fit_actual(), ImageZoom::Fit);
        assert!(!ImageZoom::Percent(150).is_pixelated());
        assert!(ImageZoom::Percent(200).is_pixelated());
    }
}
