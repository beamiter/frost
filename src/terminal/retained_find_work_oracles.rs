//! Production retained Find scope, with independent source-access counting.
use super::*;
use crate::search::{
    SearchEngine, SearchState, MAX_RETAINED_FIND_ROWS, MAX_RETAINED_FIND_SOURCE_BYTES,
};
fn filled(rows: usize, columns: usize) -> TerminalState {
    let mut t = TerminalState::new(columns, 2);
    t.set_max_scrollback(rows);
    let mut row = vec![b'x'; columns];
    row.extend_from_slice(b"\r\n");
    for _ in 0..rows / 256 {
        t.process_input(&row.repeat(256));
    }
    t
}
#[test]
fn no_hit_retained_find_has_total_byte_and_row_bounds() {
    for columns in [8, 512] {
        let t = filled(32768, columns);
        assert!(t.scrollback_len() > MAX_RETAINED_FIND_ROWS);
        for regex in [false, true] {
            let mut state = SearchState::new();
            state.set_query("QZABSENT");
            state.use_regex = regex;
            state.case_sensitive = true;
            FIND_SOURCE_ROWS.with(|c| c.set(0));
            let start = std::time::Instant::now();
            state.refresh_matches(&t, 7, false);
            let read = FIND_SOURCE_ROWS.with(|c| c.get());
            let scope = state.coverage.as_ref().unwrap();
            println!("FROST_FIND_BOUND columns={columns} regex={regex} total={} visited={read} charged_source_upper={} start={} end={} partial={} elapsed_us={}",scope.total_rows,scope.source_bytes_upper,scope.start,scope.end,scope.partial(),start.elapsed().as_micros());
            assert_eq!(read, scope.rows_visited);
            assert!(read <= MAX_RETAINED_FIND_ROWS);
            assert!(scope.source_bytes_upper <= MAX_RETAINED_FIND_SOURCE_BYTES);
            assert!(scope.partial());
            assert!(state.matches.is_empty());
            assert!(state
                .coverage_status("No matches".into())
                .contains("No matches in search scope · Partial:"));
        }
    }
}
#[test]
fn short_logs_on_a_wide_terminal_reach_older_hits_without_charging_padding() {
    let mut t = TerminalState::new(512, 2);
    t.set_max_scrollback(5100);
    t.process_input("é target\r\n".as_bytes());
    t.process_input(&b"ok\r\n".repeat(5000));
    assert_eq!(t.scrollback_len(), 5000);
    for regex in [false, true] {
        let mut state = SearchState::new();
        state.set_query("target");
        state.use_regex = regex;
        state.refresh_matches(&t, 7, false);
        let window = state.coverage.as_ref().unwrap();
        assert_eq!(window.rows_visited, 5002);
        assert!(!window.partial());
        assert_eq!(
            window.source_bytes_upper,
            512 * 2 * 4 + "é target".len() + 4999 * 2
        );
        let hit = state.current_match().unwrap();
        assert_eq!((hit.line, hit.col_start, hit.col_end), (0, 2, 8));
    }
}

#[test]
fn retained_budget_counts_utf8_and_preserves_the_encoded_and_live_upper_bounds() {
    let mut t = TerminalState::new(24, 2);
    t.process_input("éé\r\n中文\r\nok\r\n".as_bytes());
    assert_eq!(t.scrollback_len(), 2);
    let fixed = 24 * 4;
    let cost = 3 * fixed + "éé".len();
    for (bytes, rows, charged) in [
        (fixed - 1, 0, 0),
        (3 * fixed - 1, 2, 2 * fixed),
        (cost - 1, 3, 3 * fixed),
        (cost, 4, cost),
    ] {
        let scope = t.retained_find_window(MAX_RETAINED_FIND_ROWS, bytes);
        assert_eq!((scope.rows(), scope.source_bytes_upper), (rows, charged));
        assert_eq!(scope.partial(), rows < 4);
    }
    assert_eq!(t.retained_find_window(2, cost).rows(), 2);
}

#[test]
fn ordinary_results_regex_memo_and_absolute_coordinates_are_preserved() {
    let mut t = TerminalState::new(24, 4);
    t.process_input("needle A\r\n中é needle B\r\nneedle C\r\n\r\n".as_bytes());
    for regex in [false, true] {
        for sensitive in [false, true] {
            let mut state = SearchState::new();
            state.set_query("needle");
            state.use_regex = regex;
            state.case_sensitive = sensitive;
            let expected =
                SearchEngine::search_lines(t.search_lines(), "needle", regex, sensitive, &mut None)
                    .0;
            state.refresh_matches(&t, 7, false);
            assert_eq!(state.matches, expected);
            assert!(!state.coverage.as_ref().unwrap().partial());
            let cached = state.regex_memo_identity();
            state.refresh_matches(&t, 7, true);
            assert_eq!(cached, state.regex_memo_identity());
        }
    }
    let mut large = filled(16384, 8);
    large.process_input(b"needle\r\n");
    let mut state = SearchState::new();
    state.set_query("needle");
    state.refresh_matches(&large, 7, false);
    assert!(state.coverage.as_ref().unwrap().partial());
    assert!(state
        .matches
        .iter()
        .all(|m| m.line >= state.coverage.as_ref().unwrap().start));
    assert_eq!(
        state.matches.last().unwrap().line,
        large.scrollback_len() + large.vt.screen.cursor_row.saturating_sub(1)
    );
}
#[test]
fn preview_keeps_reading_and_first_explicit_navigation_selects_an_edge() {
    let mut t = TerminalState::new(12, 3);
    for _ in 0..20 {
        t.process_input(b"needle\r\n");
    }
    t.scroll(5);
    let before = t.viewport_absolute_start();
    for previous in [false, true] {
        let mut state = SearchState::new();
        state.set_query("needle");
        state.refresh_matches(&t, 7, false);
        state.preview_without_navigation();
        assert_eq!(before, t.viewport_absolute_start());
        let mut dirty = false;
        state.navigate(&t, &mut dirty, 7, crate::search::FindMove::step(previous));
        assert_eq!(
            state.current_match_index,
            if previous { state.matches.len() - 1 } else { 0 }
        );
        assert_eq!(
            before,
            t.viewport_absolute_start(),
            "only host explicit reveal may scroll"
        );
    }
}
#[test]
fn row_navigation_at_the_match_limit_never_rescans_clean_sources() {
    use crate::search::{FindMove, MAX_SEARCH_MATCHES};
    let t = filled(512, 96);
    let mut state = SearchState::new();
    state.set_query("x");
    state.refresh_matches(&t, 7, false);
    assert_eq!(state.matches.len(), MAX_SEARCH_MATCHES);
    let mut starts = Vec::new();
    for (i, hit) in state.matches.iter().enumerate() {
        if i == 0 || state.matches[i - 1].line != hit.line {
            starts.push(i);
        }
    }
    assert_eq!(state.matching_rows, starts.len());
    FIND_SOURCE_ROWS.with(|c| c.set(0));
    let mut dirty = false;
    state.navigate(&t, &mut dirty, 7, FindMove::Last);
    assert_eq!(state.current_match_index, MAX_SEARCH_MATCHES - 1);
    for &i in &starts {
        state.navigate(&t, &mut dirty, 7, FindMove::NextRow);
        assert_eq!(state.current_match_index, i);
    }
    state.navigate(&t, &mut dirty, 7, FindMove::First);
    for &i in starts.iter().rev() {
        state.navigate(&t, &mut dirty, 7, FindMove::PreviousRow);
        assert_eq!(state.current_match_index, i);
    }
    assert_eq!(FIND_SOURCE_ROWS.with(|c| c.get()), 0);
}

#[test]
fn empty_invalid_query_and_other_session_do_not_adopt_old_source() {
    let t = filled(1024, 8);
    let mut state = SearchState::new();
    FIND_SOURCE_ROWS.with(|c| c.set(0));
    state.refresh_matches(&t, 1, false);
    assert_eq!(FIND_SOURCE_ROWS.with(|c| c.get()), 0);
    assert!(state.coverage.is_none());
    state.set_query("[");
    state.use_regex = true;
    FIND_SOURCE_ROWS.with(|c| c.set(0));
    state.refresh_matches(&t, 1, false);
    assert_eq!(FIND_SOURCE_ROWS.with(|c| c.get()), 0);
    assert!(state.error_message.is_some());
    let mut other = TerminalState::new(8, 3);
    other.process_input(b"needle\r\n");
    state.set_query("needle");
    state.use_regex = false;
    state.refresh_matches(&other, 2, true);
    assert_eq!(state.matches.len(), 1);
    assert!(state.matches[0].line < 3);
    let mut dirty = false;
    state.navigate(&t, &mut dirty, 1, crate::search::FindMove::Next);
    assert!(state.matches.is_empty());
}
