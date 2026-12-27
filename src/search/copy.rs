//! Copy from the exact physical source row used by Find. No terminal selection,
//! reflowed viewport text, style escapes, or adjacent soft-wrapped rows.
use super::{
    Arc, FindLine, SearchEngine, SearchMatch, SearchRow, SearchScratch, SearchState, TerminalState,
    MAX_RETAINED_FIND_ROWS, MAX_RETAINED_FIND_SOURCE_BYTES,
};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FindCopy {
    Match,
    Line,
}

// Scrolling the viewport alone never changes a physical hit. PTY batches,
// resizes, history edits and screen changes do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CopySource {
    grid: u64,
    history: u64,
    alternate: bool,
}

impl CopySource {
    pub(super) fn capture(terminal: &TerminalState) -> Self {
        Self {
            grid: terminal.grid_version,
            history: terminal.scroll_history().revision,
            alternate: terminal.is_alt_buffer_active(),
        }
    }
}

const STALE: &str = "Find result changed. Choose a current match to copy.";
const UNSAFE: &str = "Not copied. Text contains control or visual-spoofing characters.";

impl SearchState {
    pub(crate) fn copy_identity(&self) -> Arc<()> {
        self.copy_identity.clone()
    }

    pub(super) fn retire_copy(&mut self) {
        self.copy_identity = Arc::new(());
        self.copy_source = None;
    }

    /// Cheap enough for each draw. Never decode, search or allocate here.
    pub(crate) fn can_copy(
        &self,
        terminal: &TerminalState,
        session_id: usize,
        dirty: bool,
    ) -> bool {
        self.can_present(session_id, dirty)
            && self.copy_source == Some(CopySource::capture(terminal))
            && self.current_match_anchor.is_some_and(|(row, found)| {
                self.current_match() == Some(found)
                    && terminal.raw_row_id_at_absolute(found.line) == Some(row)
            })
    }

    pub(crate) fn copy_text(
        &self,
        terminal: &TerminalState,
        session_id: usize,
        dirty: bool,
        part: FindCopy,
    ) -> Result<String, &'static str> {
        if !self.can_copy(terminal, session_id, dirty) {
            return Err(STALE);
        }
        let found = self.current_match().ok_or(STALE)?;
        // Restrict the normal budgeted reader to this one source row.
        let mut scope = terminal.retained_find_scope(MAX_RETAINED_FIND_ROWS);
        if !(scope.start..scope.end).contains(&found.line) {
            return Err(STALE);
        }
        scope.start = found.line;
        scope.end = found.line + 1;
        let line = terminal
            .retained_find_lines(&mut scope, MAX_RETAINED_FIND_SOURCE_BYTES)
            .next()
            .ok_or(STALE)?;

        let mut scratch = SearchScratch::default();
        // A raw row identity can survive in-place writes. Recheck the hit on
        // that row alone, using Find's literal and cached regex semantics.
        if !self.still_matches(&line, &mut scratch, found) {
            return Err(STALE);
        }
        let original = scratch.find_row(&line, false);
        let columns = match part {
            FindCopy::Match => found.col_start..found.col_end,
            // Only rich rows have annotated spans to certify. Plain text
            // with an unsafe character must fail regardless of its length.
            FindCopy::Line => 0..original.columns.last().map_or(0, |&(_, end)| end),
        };
        let text = match part {
            FindCopy::Match => original.original_columns(columns.clone()).ok_or(STALE)?,
            FindCopy::Line => original.text,
        };
        if text.is_empty() {
            return Err(STALE);
        }
        if crate::review_text::line_is_unsafe(text)
            && !terminal.find_columns_are_certified(&line, columns, text)
        {
            return Err(UNSAFE);
        }
        Ok(text.to_owned())
    }

    fn still_matches(
        &self,
        line: &FindLine<'_>,
        scratch: &mut SearchScratch,
        found: SearchMatch,
    ) -> bool {
        let mut matches = Vec::new();
        if self.use_regex {
            let Some(regex) = self
                .regex_cache
                .as_ref()
                .and_then(|c| c.compiled.as_ref().ok())
            else {
                return false;
            };
            SearchEngine::collect_regex_line(
                found.line,
                scratch.find_row(line, false),
                regex,
                &mut matches,
            );
        } else {
            let folded: String;
            let query = if self.case_sensitive {
                self.query.as_str()
            } else {
                folded = self.query.chars().flat_map(char::to_lowercase).collect();
                &folded
            };
            SearchEngine::collect_plaintext_line(
                found.line,
                scratch.find_row(line, !self.case_sensitive),
                query,
                query.chars().count(),
                self.whole_word,
                &mut matches,
            );
        }
        matches.contains(&found)
    }
}

impl SearchRow<'_> {
    /// Map physical edges back to original scalar boundaries. Every scalar
    /// of an annotated glyph shares one span, even for a partial regex hit.
    fn original_columns(&self, columns: Range<usize>) -> Option<&str> {
        let (first, end) = if self.columns.is_empty() {
            (columns.start, columns.end)
        } else {
            (
                self.columns
                    .partition_point(|&(start, _)| start < columns.start),
                self.columns
                    .partition_point(|&(start, _)| start < columns.end),
            )
        };
        if first >= end
            || self.span_at(first)?.0 != columns.start
            || self.span_at(end - 1)?.1 != columns.end
        {
            return None;
        }
        if self.text.is_ascii() {
            return self.text.get(first..end);
        }
        let mut offsets = self.text.char_indices();
        let start = offsets.nth(first)?.0;
        let stop = offsets
            .nth(end - first - 1)
            .map_or(self.text.len(), |(i, _)| i);
        self.text.get(start..stop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::{NativeGraphemeLayout, FIND_SOURCE_ROWS};
    use FindCopy::{Line, Match};

    fn find(terminal: &TerminalState, query: &str, regex: bool) -> SearchState {
        let mut state = SearchState::new();
        state.toggle();
        state.use_regex = regex;
        assert!(state.set_query(query));
        state.refresh_matches(terminal, 7, false);
        state
    }

    #[test]
    fn original_matches_are_physical_and_decode_only_the_target_row() {
        let mut terminal = TerminalState::new(32, 3);
        terminal.process_batch("  Île İK\r\n\x1b[31m界 Name  #4\x1b[0m\r\nplain".as_bytes());
        for retained in [false, true] {
            if retained {
                terminal.process_batch(b"\r\n\r\n\r\n");
                terminal.scroll(1);
            }
            for (query, regex, expected, line) in [
                ("i\u{307}k", false, "İK", "  Île İK"),
                ("île", false, "Île", "  Île İK"),
                ("界 n", false, "界 N", "界 Name  #4"),
                (r"na\w+", true, "Name", "界 Name  #4"),
                ("N$", true, "n", "plain"),
            ] {
                let state = find(&terminal, query, regex);
                let identity = state.copy_identity();
                FIND_SOURCE_ROWS.with(|n| n.set(0));
                assert!(state.can_copy(&terminal, 7, false));
                assert_eq!(FIND_SOURCE_ROWS.with(|n| n.get()), 0);
                assert_eq!(
                    state.copy_text(&terminal, 7, false, Match).as_deref(),
                    Ok(expected)
                );
                assert_eq!(FIND_SOURCE_ROWS.with(|n| n.get()), 1);
                assert_eq!(
                    state.copy_text(&terminal, 7, false, Line).as_deref(),
                    Ok(line)
                );
                assert_eq!(FIND_SOURCE_ROWS.with(|n| n.get()), 2);
                assert!(Arc::ptr_eq(&identity, &state.copy_identity()));
            }
        }
    }

    #[test]
    fn copy_never_joins_wrapped_rows_or_skips_to_another_match() {
        let mut terminal = TerminalState::new(8, 3);
        terminal.process_batch(b"read ABCread DEF");
        let mut state = find(&terminal, "read", false);
        let first = state.copy_identity();
        assert_eq!(
            state.copy_text(&terminal, 7, false, Line).as_deref(),
            Ok("read ABC")
        );
        let mut dirty = false;
        state.navigate(&terminal, &mut dirty, 7, crate::search::FindMove::Next);
        let second = state.copy_identity();
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(
            state.copy_text(&terminal, 7, false, Line).as_deref(),
            Ok("read DEF")
        );
        state.navigate(&terminal, &mut dirty, 7, crate::search::FindMove::Previous);
        assert!(!Arc::ptr_eq(&first, &state.copy_identity()));
        assert_eq!(state.copy_text(&terminal, 8, false, Match), Err(STALE));
        assert_eq!(state.copy_text(&terminal, 7, true, Match), Err(STALE));
        terminal.process_batch(b"\x1b[Hread XYZ");
        assert_eq!(state.copy_text(&terminal, 7, false, Line), Err(STALE));
        let before_refresh = state.copy_identity();
        state.refresh_matches(&terminal, 7, true);
        assert!(!Arc::ptr_eq(&before_refresh, &state.copy_identity()));
        assert_eq!(
            state.copy_text(&terminal, 7, false, Line).as_deref(),
            Ok("read XYZ")
        );
        // A low-level edit may precede the enclosing PTY batch's dirty event.
        terminal.process_input(b"\x1b[Hgone XYZ");
        assert_eq!(state.copy_text(&terminal, 7, false, Match), Err(STALE));
        state.invalidate_results();
        assert!(!state.can_copy(&terminal, 7, false));
    }

    #[test]
    fn rejected_edits_suspend_copy_even_after_refresh_or_navigation() {
        let mut terminal = TerminalState::new(20, 2);
        terminal.process_batch(b"needle\r\nNEEDLE");
        let mut state = find(&terminal, "needle", false);
        for invalid in [
            "need\nle",
            "need\u{202e}le",
            &"a".repeat(crate::search::MAX_SEARCH_QUERY_BYTES + 1),
        ] {
            let before = state.copy_identity();
            let hit = state.current_match();
            assert!(!state.set_query(invalid));
            assert_eq!(state.current_match(), hit);
            assert_eq!(state.query, "needle");
            assert!(!Arc::ptr_eq(&before, &state.copy_identity()));
            assert!(!state.refresh_matches(&terminal, 7, true));
            state.navigate(&terminal, &mut true, 7, crate::search::FindMove::Next);
            assert_eq!(state.current_match(), hit);
            assert!(!state.can_present(7, false));
            assert!(!state.feedback(true, false).can_navigate);
            assert!(state.feedback(false, false).error.is_some());
            assert!(!state.can_copy(&terminal, 7, false));
            assert!(state.set_query("needle"));
            state.refresh_matches(&terminal, 7, false);
            assert!(state.can_copy(&terminal, 7, false));
        }
        let identity = state.copy_identity();
        state.close();
        assert!(!Arc::ptr_eq(&identity, &state.copy_identity()));
        assert_eq!(state.copy_text(&terminal, 7, false, Match), Err(STALE));
        state.toggle();
        assert!(!state.can_copy(&terminal, 7, false));
        state.refresh_matches(&terminal, 7, false);
        assert!(state.can_copy(&terminal, 7, false));
        state.toggle_regex();
        assert!(!state.can_copy(&terminal, 7, false));
        state.set_query("[");
        state.refresh_matches(&terminal, 7, false);
        assert!(!state.can_copy(&terminal, 7, false));
    }

    #[test]
    fn opening_paste_suspends_old_targets_through_refresh_and_reordering() {
        let mut terminal = TerminalState::new(20, 4);
        terminal.process_batch(b"old one\r\nold two");
        let mut state = find(&terminal, "old", false);
        let button = state.copy_identity();
        let first = state.begin_opening_paste();
        assert!(!Arc::ptr_eq(&button, &state.copy_identity()));
        let current = state.begin_opening_paste();
        assert!(!state.finish_opening_paste(&first, Some("two".into())));
        assert!(state.opening_paste_pending());
        assert!(!state.can_present(7, false));
        assert_eq!(state.copy_text(&terminal, 7, false, Line), Err(STALE));
        let hit = state.current_match();
        let mut dirty = true;
        state.navigate(&terminal, &mut dirty, 7, crate::search::FindMove::Next);
        assert!(dirty);
        assert_eq!(state.current_match(), hit);
        terminal.process_batch(b"\r\nnew three");
        state.refresh_matches(&terminal, 7, true);
        assert!(state.opening_paste_pending());
        assert!(!state.feedback(false, false).can_navigate);
        assert!(!state.can_copy(&terminal, 7, false));
        assert!(state.finish_opening_paste(&current, Some("new".into())));
        assert!(!state.finish_opening_paste(&current, Some("old".into())));
        assert_eq!(state.query, "new");
        state.refresh_matches(&terminal, 7, false);
        assert_eq!(
            state.copy_text(&terminal, 7, false, Line).as_deref(),
            Ok("new three")
        );
        let invalid = state.begin_opening_paste();
        assert!(state.finish_opening_paste(&invalid, Some("on\ne".into())));
        state.refresh_matches(&terminal, 7, false);
        assert!(state.query_rejected());
        assert!(!state.opening_paste_pending());
        assert!(!state.can_copy(&terminal, 7, false));
    }

    #[test]
    fn opening_paste_never_overwrites_a_later_edit_or_opening() {
        let mut terminal = TerminalState::new(20, 4);
        terminal.process_batch(b"old");
        let mut state = find(&terminal, "old", false);
        for value in [None, Some(String::new())] {
            let token = state.begin_opening_paste();
            assert!(state.finish_opening_paste(&token, value));
            assert_eq!(state.query, "old");
            assert!(!state.opening_paste_pending());
        }
        let blur = state.begin_opening_paste();
        state.cancel_opening_paste();
        let same = state.begin_opening_paste();
        state.set_query("old");
        assert!(!state.opening_paste_pending());
        let edit = state.begin_opening_paste();
        state.push_query_text("er");
        assert!(!state.opening_paste_pending());
        let delete = state.begin_opening_paste();
        state.backspace();
        assert!(!state.opening_paste_pending());
        let mode = state.begin_opening_paste();
        state.toggle_case_sensitive();
        assert!(!state.opening_paste_pending());
        let close = state.begin_opening_paste();
        state.close();
        let closed = state.begin_opening_paste();
        assert!(!state.opening_paste_pending());
        state.toggle();
        let history = state.begin_opening_paste();
        state.history_prev();
        assert!(!state.opening_paste_pending());
        let latest = state.begin_opening_paste();
        for stale in [blur, same, edit, delete, mode, close, closed, history] {
            assert!(!state.finish_opening_paste(&stale, Some("late".into())));
            assert!(state.opening_paste_pending());
        }
        assert_eq!(state.query, "olde");
        assert!(state.finish_opening_paste(&latest, Some("old".into())));
        assert_eq!(state.query, "old");
    }

    #[test]
    fn scroll_and_eviction_preserve_only_the_identical_source() {
        let mut terminal = TerminalState::new(32, 2);
        terminal.set_max_scrollback(2);
        terminal.process_batch(b"red ONE\r\nred TWO\r\nred THREE\r\nred FOUR");
        let mut state = find(&terminal, "red", false);
        terminal.scroll(1);
        assert_eq!(
            state.copy_text(&terminal, 7, false, Line).as_deref(),
            Ok("red ONE")
        );
        terminal.process_batch(b"\r\nred FIVE");
        assert!(!state.can_copy(&terminal, 7, false));
        state.refresh_matches(&terminal, 7, true);
        assert_eq!(
            state.copy_text(&terminal, 7, false, Line).as_deref(),
            Ok("red TWO")
        );
        terminal.process_batch(b"\x1b[?1049h\x1b[Hred ALT");
        assert_eq!(state.copy_text(&terminal, 7, false, Line), Err(STALE));
        state.refresh_matches(&terminal, 7, false);
        assert_eq!(
            state.copy_text(&terminal, 7, false, Line).as_deref(),
            Ok("red ALT")
        );
        terminal.process_batch(b"\x1b[?1049l");
        assert_eq!(state.copy_text(&terminal, 7, false, Line), Err(STALE));
        state.refresh_matches(&terminal, 7, false);
        terminal.on_resize(28, 2);
        assert_eq!(state.copy_text(&terminal, 7, false, Line), Err(STALE));
    }

    #[test]
    fn whole_glyphs_survive_partial_hits_without_borrowing_clipboard_authority() {
        let mut terminal = TerminalState::new(40, 3);
        assert!(terminal.enable_native_grapheme_layout(NativeGraphemeLayout::ReversibleWrap));
        let row = "e\u{301}界👍🏽";
        let joined = "👩\u{200d}💻";
        terminal.process_batch(format!("{row}\r\n{joined}X\r\n{joined}\u{fffd}").as_bytes());
        for archived in [false, true] {
            if archived {
                terminal.process_batch(b"\r\n\r\n\r\n");
            }
            for (query, expected) in [("\u{301}", "e\u{301}"), ("🏽", "👍🏽"), ("界👍", "界👍🏽")]
            {
                let state = find(&terminal, query, true);
                assert_eq!(
                    state.copy_text(&terminal, 7, false, Match).as_deref(),
                    Ok(expected)
                );
                assert_eq!(
                    state.copy_text(&terminal, 7, false, Line).as_deref(),
                    Ok(row)
                );
            }
            let mut state = find(&terminal, "💻", false);
            if cfg!(feature = "native-grapheme-stable") {
                assert_eq!(
                    state.copy_text(&terminal, 7, false, Match).as_deref(),
                    Ok(joined)
                );
                assert_eq!(
                    state.copy_text(&terminal, 7, false, Line).unwrap(),
                    format!("{joined}X")
                );
            } else {
                assert_eq!(state.copy_text(&terminal, 7, false, Match), Err(UNSAFE));
            }
            let mut dirty = false;
            state.navigate(&terminal, &mut dirty, 7, crate::search::FindMove::Next);
            assert_eq!(state.copy_text(&terminal, 7, false, Line), Err(UNSAFE));
            let mut scope = terminal.retained_find_scope(32);
            scope.start = 1;
            scope.end = 2;
            let line = terminal
                .retained_find_lines(&mut scope, 4096)
                .next()
                .unwrap();
            for (span, text) in [
                (0..0, ""),
                (0..1, joined),
                (1..2, joined),
                (0..2, "👩"),
                (0..2, "👩\u{200d}💻\u{202e}"),
                (0..3, joined),
            ] {
                assert!(!terminal.find_columns_are_certified(&line, span, text));
            }
        }
    }
}
