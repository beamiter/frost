//! Copy the exact physical source rows used by Find. No terminal selection,
//! reflowed viewport text, style escapes, or non-matching continuations.
use super::{
    Arc, FindLine, SearchEngine, SearchRow, SearchScratch, SearchState, TerminalState,
    MAX_RETAINED_FIND_ROWS, MAX_RETAINED_FIND_SOURCE_BYTES, MAX_SEARCH_MATCHES,
};
use crate::block_hit_copy::MAX_COPY_BYTES;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FindCopy {
    Match,
    Line,
    Rows,
    Matches,
}

impl FindCopy {
    pub(crate) fn batch(self) -> bool {
        matches!(self, Self::Rows | Self::Matches)
    }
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

const PARTIAL: &str = "Only part of the terminal was searched. Copy a single row instead.";
const CAPPED: &str = "Match limit reached. Narrow the search to copy all results.";
const TOO_LARGE: &str = "Find results exceed 1 MiB. Narrow the search to copy them.";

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

    /// A batch promises every matching row or occurrence. Never export an incomplete list
    /// or silently drop rows at either the scan or clipboard limit.
    pub(crate) fn batch_copy_error(&self) -> Option<&'static str> {
        let Some(coverage) = &self.coverage else {
            return Some(STALE);
        };
        if self.matches.len() >= MAX_SEARCH_MATCHES {
            Some(CAPPED)
        } else if coverage.partial() || coverage.rows_visited < coverage.rows() {
            Some(PARTIAL)
        } else {
            None
        }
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
        let selected = self.current_match().ok_or(STALE)?;
        let hits = if part.batch() {
            if let Some(reason) = self.batch_copy_error() {
                return Err(reason);
            }
            self.matches.as_slice()
        } else {
            std::slice::from_ref(&selected)
        };
        // The raw ID of a row can survive in-place writes. Verify the actual
        // occurrences against the cached regex or folded literal, reusing
        // buffers across rows. Decode only rows represented in the result.
        let regex = if self.use_regex {
            Some(
                self.regex_cache
                    .as_ref()
                    .and_then(|c| c.compiled.as_ref().ok())
                    .ok_or(STALE)?,
            )
        } else {
            None
        };
        let fold = !self.use_regex && !self.case_sensitive;
        let folded = fold.then(|| {
            self.query
                .chars()
                .flat_map(char::to_lowercase)
                .collect::<String>()
        });
        let query = folded.as_deref().unwrap_or(&self.query);
        let query_chars = query.chars().count();
        let mut scratch = SearchScratch::default();
        let mut verified = Vec::new();
        let mut output = String::new();
        let mut scope = terminal.retained_find_scope(MAX_RETAINED_FIND_ROWS);
        let bounds = scope.start..scope.end;
        for group in hits.chunk_by(|a, b| a.line == b.line) {
            let found = group[0];
            if !bounds.contains(&found.line) {
                return Err(STALE);
            }
            // Keep source_bytes_upper cumulative over this entire operation.
            scope.start = found.line;
            scope.end = found.line + 1;
            let line = terminal
                .retained_find_lines(&mut scope, MAX_RETAINED_FIND_SOURCE_BYTES)
                .next()
                .ok_or(STALE)?;
            verified.clear();
            let row = scratch.find_row(&line, fold);
            if let Some(regex) = regex {
                SearchEngine::collect_regex_line(found.line, row, regex, &mut verified);
            } else {
                SearchEngine::collect_plaintext_line(
                    found.line,
                    row,
                    query,
                    query_chars,
                    self.whole_word,
                    &mut verified,
                );
            }
            let valid = if part.batch() {
                verified == group
            } else {
                verified.contains(&found)
            };
            if !valid {
                return Err(STALE);
            }

            let original = if fold {
                scratch.find_row(&line, false)
            } else {
                row
            };
            // Verify and decode the source once per row. Overlapping
            // literals and repeated matches keep their navigation order.
            let mut cursor = SourceCursor::new(original.text);
            let fragments = if part == FindCopy::Matches {
                group
            } else {
                &group[..1]
            };
            for hit in fragments {
                let columns = matches!(part, FindCopy::Match | FindCopy::Matches)
                    .then_some(hit.col_start..hit.col_end);
                let text = original.copy_fragment(terminal, &line, columns, &mut cursor)?;
                if part.batch()
                    && output.len() + usize::from(!output.is_empty()) + text.len() > MAX_COPY_BYTES
                {
                    return Err(TOO_LARGE);
                }
                if !output.is_empty() {
                    output.push('\n');
                }
                output.push_str(text);
            }
            scratch.release_oversized();
        }
        Ok(output)
    }
}

// Remember the previous *start*, not end, since literal hits can overlap.
// A dense Unicode row only walks the gaps and the text being copied.
struct SourceCursor {
    ascii: bool,
    scalar: usize,
    byte: usize,
}

impl SourceCursor {
    fn new(text: &str) -> Self {
        Self {
            ascii: text.is_ascii(),
            scalar: 0,
            byte: 0,
        }
    }
}

impl SearchRow<'_> {
    fn copy_fragment(
        &self,
        terminal: &TerminalState,
        line: &FindLine<'_>,
        columns: Option<Range<usize>>,
        cursor: &mut SourceCursor,
    ) -> Result<&str, &'static str> {
        let (text, columns) = match columns {
            Some(span) => (
                self.original_columns(span.clone(), cursor).ok_or(STALE)?,
                span,
            ),
            // Only rich rows have annotated spans to certify. Plain text
            // with an unsafe character must fail regardless of its length.
            None => (self.text, 0..self.columns.last().map_or(0, |&(_, end)| end)),
        };
        if text.is_empty() {
            return Err(STALE);
        }
        if crate::review_text::line_is_unsafe(text)
            && !terminal.find_columns_are_certified(line, columns, text)
        {
            return Err(UNSAFE);
        }
        Ok(text)
    }

    /// Map physical edges back to original scalar boundaries. Every scalar
    /// of an annotated glyph shares one span, even for a partial regex hit.
    fn original_columns(&self, columns: Range<usize>, cursor: &mut SourceCursor) -> Option<&str> {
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
        if cursor.ascii {
            return self.text.get(first..end);
        }
        let tail = self.text.get(cursor.byte..)?;
        let mut offsets = tail.char_indices();
        let start = offsets.nth(first.checked_sub(cursor.scalar)?)?.0;
        cursor.scalar = first;
        cursor.byte += start;
        let stop = offsets.nth(end - first - 1).map_or(tail.len(), |(i, _)| i);
        tail.get(start..stop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::{NativeGraphemeLayout, FIND_SOURCE_ROWS};
    use FindCopy::{Line, Match, Matches};

    fn find(terminal: &TerminalState, query: &str, regex: bool) -> SearchState {
        let mut state = SearchState::new();
        state.toggle();
        state.use_regex = regex;
        assert!(state.set_query(query));
        state.refresh_matches(terminal, 7, false);
        state
    }

    #[test]
    fn batch_copy_reads_only_matching_rows_in_source_order_and_preserves_selection() {
        let mut terminal = TerminalState::new(40, 4);
        terminal.set_max_scrollback(128);
        terminal.process_batch(b"  \x1b[1;33mHit\x1b[0m HIT\r\n");
        terminal.process_batch(&b"not included\r\n".repeat(67));
        terminal.process_batch("中hit here\r\nHit HIT\r\nHit HIT".as_bytes());
        terminal.scroll(13);
        let viewport = terminal.viewport_absolute_start();
        let expected = "  Hit HIT\n中hit here\nHit HIT\nHit HIT";
        for (pattern, regex) in [("hit", false), ("h[i]t", true)] {
            let mut state = find(&terminal, pattern, regex);
            assert_eq!(state.matches.len(), 7);
            assert_eq!(state.matching_rows, 4);
            state.navigate(&terminal, &mut false, 7, crate::search::FindMove::Last);
            let identity = state.copy_identity();
            let selected = state.current_match();
            FIND_SOURCE_ROWS.with(|n| n.set(0));
            assert_eq!(state.batch_copy_error(), None);
            assert_eq!(FIND_SOURCE_ROWS.with(|n| n.get()), 0);
            assert_eq!(
                state
                    .copy_text(&terminal, 7, false, FindCopy::Rows)
                    .as_deref(),
                Ok(expected)
            );
            assert_eq!(FIND_SOURCE_ROWS.with(|n| n.get()), 4);
            FIND_SOURCE_ROWS.with(|n| n.set(0));
            assert_eq!(
                state.copy_text(&terminal, 7, false, Matches).as_deref(),
                Ok("Hit\nHIT\nhit\nHit\nHIT\nHit\nHIT")
            );
            assert_eq!(FIND_SOURCE_ROWS.with(|n| n.get()), 4);
            assert_eq!(state.current_match(), selected);
            assert!(Arc::ptr_eq(&identity, &state.copy_identity()));
            assert_eq!(terminal.viewport_absolute_start(), viewport);
        }
    }

    #[test]
    fn copy_hits_preserves_overlapping_literals_folded_text_and_complete_glyphs() {
        let mut terminal = TerminalState::new(64, 3);
        assert!(terminal.enable_native_grapheme_layout(NativeGraphemeLayout::ReversibleWrap));
        terminal.process_batch("界界界 İk İK\r\nXxXx e\u{301} e\u{301}\r\nαβ αβ".as_bytes());
        for (query, regex, expected) in [
            ("界界", false, "界界\n界界"),
            ("xx", false, "Xx\nxX\nXx"),
            ("xx", true, "Xx\nXx"),
            ("i\u{307}k", false, "İk\nİK"),
            ("\u{301}", true, "e\u{301}\ne\u{301}"),
            ("[αβ]", true, "α\nβ\nα\nβ"),
            ("αβ αβ", true, "αβ αβ"),
        ] {
            let state = find(&terminal, query, regex);
            assert_eq!(
                state.copy_text(&terminal, 7, false, Matches).as_deref(),
                Ok(expected),
                "{query}"
            );
        }
    }

    #[test]
    fn copy_hits_rechecks_every_span_and_rejects_unsafe_or_stale_results_atomically() {
        let mut terminal = TerminalState::new(32, 3);
        terminal.process_batch("ok ok\r\nok \u{fffd}".as_bytes());
        let unsafe_hits = find(&terminal, r"ok|\x{fffd}", true);
        assert_eq!(
            unsafe_hits.copy_text(&terminal, 7, false, Matches),
            Err(UNSAFE)
        );
        let mut state = find(&terminal, "ok", false);
        assert_eq!(
            state.copy_text(&terminal, 7, false, Matches).as_deref(),
            Ok("ok\nok\nok")
        );
        assert_eq!(state.copy_text(&terminal, 8, false, Matches), Err(STALE));
        assert_eq!(state.copy_text(&terminal, 7, true, Matches), Err(STALE));
        state.matches[1].col_start += 1;
        assert_eq!(state.copy_text(&terminal, 7, false, Matches), Err(STALE));
        state.refresh_matches(&terminal, 7, false);
        let _ = state.begin_opening_paste();
        assert_eq!(state.copy_text(&terminal, 7, false, Matches), Err(STALE));
    }

    #[test]
    fn batch_copy_is_atomic_across_unsafe_rows_stale_results_and_pending_edits() {
        let mut terminal = TerminalState::new(32, 4);
        terminal.process_batch("OK foo\r\nfoo \u{fffd}\r\nfoo bar".as_bytes());
        let mut state = find(&terminal, "foo", false);
        assert_eq!(
            state.copy_text(&terminal, 7, false, FindCopy::Rows),
            Err(UNSAFE)
        );
        assert_eq!(
            state.copy_text(&terminal, 7, false, Line).as_deref(),
            Ok("OK foo")
        );
        terminal.process_batch(b"\x1b[2;1H\x1b[2Kfoo clean");
        assert_eq!(
            state.copy_text(&terminal, 7, false, FindCopy::Rows),
            Err(STALE)
        );
        state.refresh_matches(&terminal, 7, true);
        assert_eq!(
            state
                .copy_text(&terminal, 7, false, FindCopy::Rows)
                .as_deref(),
            Ok("OK foo\nfoo clean\nfoo bar")
        );
        assert_eq!(
            state.copy_text(&terminal, 7, true, FindCopy::Rows),
            Err(STALE)
        );
        assert_eq!(
            state.copy_text(&terminal, 9, false, FindCopy::Rows),
            Err(STALE)
        );
        // An unrelated stale hit must invalidate the full batch even when
        // the selected row and its coordinates have not changed.
        state.matches[2].col_start += 1;
        assert_eq!(
            state.copy_text(&terminal, 7, false, FindCopy::Rows),
            Err(STALE)
        );
        state.refresh_matches(&terminal, 7, false);
        let _ = state.begin_opening_paste();
        assert_eq!(
            state.copy_text(&terminal, 7, false, FindCopy::Rows),
            Err(STALE)
        );
        assert!(!state.set_query("fo\no"));
        assert_eq!(
            state.copy_text(&terminal, 7, false, FindCopy::Rows),
            Err(STALE)
        );
    }

    #[test]
    fn batch_copy_requires_complete_scope_and_respects_the_alternate_screen() {
        let mut terminal = TerminalState::new(80, 3);
        terminal.set_max_scrollback(MAX_RETAINED_FIND_ROWS + 20);
        terminal.process_batch(&b"foo\r\n".repeat(MAX_RETAINED_FIND_ROWS + 1));
        let state = find(&terminal, "foo", false);
        assert_eq!(state.batch_copy_error(), Some(PARTIAL));
        assert_eq!(state.copy_text(&terminal, 7, false, Matches), Err(PARTIAL));
        FIND_SOURCE_ROWS.with(|n| n.set(0));
        assert_eq!(
            state.copy_text(&terminal, 7, false, FindCopy::Rows),
            Err(PARTIAL)
        );
        assert_eq!(FIND_SOURCE_ROWS.with(|n| n.get()), 0);
        assert_eq!(
            state.copy_text(&terminal, 7, false, Line).as_deref(),
            Ok("foo")
        );
        terminal.process_batch(b"\x1b[?1049h\x1b[Hfoo ALT\r\nALT foo");
        let state = find(&terminal, "foo", false);
        assert_eq!(
            state
                .copy_text(&terminal, 7, false, FindCopy::Rows)
                .as_deref(),
            Ok("foo ALT\nALT foo")
        );
        terminal.process_batch(b"\x1b[?1049l");
        assert_eq!(
            state.copy_text(&terminal, 7, false, FindCopy::Rows),
            Err(STALE)
        );

        let mut dense = TerminalState::new(96, 4);
        dense.set_max_scrollback(512);
        dense.process_batch(&[vec![b'x'; 90], b"\r\n".to_vec()].concat().repeat(250));
        let state = find(&dense, "x", false);
        assert_eq!(state.matches.len(), MAX_SEARCH_MATCHES);
        assert_eq!(state.batch_copy_error(), Some(CAPPED));
        assert_eq!(state.copy_text(&dense, 7, false, Matches), Err(CAPPED));
        FIND_SOURCE_ROWS.with(|n| n.set(0));
        assert_eq!(
            state.copy_text(&dense, 7, false, FindCopy::Rows),
            Err(CAPPED)
        );
        assert_eq!(FIND_SOURCE_ROWS.with(|n| n.get()), 0);
    }

    #[test]
    fn batch_copy_budget_includes_separators_and_never_clips_a_row() {
        let mut terminal = TerminalState::new(1024, 3);
        terminal.set_max_scrollback(1100);
        // 1024 rows of 1023 bytes, 1023 separators and one extra byte.
        let row = format!("A{}\r\n", "b".repeat(1022));
        terminal.process_batch(row.repeat(1023).as_bytes());
        terminal.process_batch(format!("A{}", "b".repeat(1023)).as_bytes());
        let state = find(&terminal, "A", false);
        assert_eq!(
            state
                .copy_text(&terminal, 7, false, FindCopy::Rows)
                .unwrap()
                .len(),
            MAX_COPY_BYTES
        );
        let full_hits = find(&terminal, ".+", true);
        assert_eq!(
            full_hits
                .copy_text(&terminal, 7, false, Matches)
                .map(|text| text.len()),
            Ok(MAX_COPY_BYTES)
        );
        // Replace a single cell by a two-byte scalar. Appending a cell
        // could wrap to the next (nonmatching) physical line.
        terminal.process_batch("\rAé".as_bytes());
        let state = find(&terminal, "A", false);
        assert_eq!(state.matching_rows, 1024);
        let full_hits = find(&terminal, ".+", true);
        assert_eq!(
            full_hits.copy_text(&terminal, 7, false, Matches),
            Err(TOO_LARGE)
        );
        assert_eq!(
            state
                .copy_text(&terminal, 7, false, FindCopy::Rows)
                .map(|text| text.len()),
            Err(TOO_LARGE)
        );
        assert_eq!(
            state.copy_text(&terminal, 7, false, Match).as_deref(),
            Ok("A")
        );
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
