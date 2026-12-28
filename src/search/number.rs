//! The one-based result field is separate from the searchable query.
//! A pending PTY update may change the result count. Validate the target
//! again against the current pane and screen when the jump is confirmed.
use super::{copy::CopySource, Arc, SearchState, TerminalState};
use jterm_core::terminal_find::{parse_match_number, MATCH_NUMBER_DIGITS};

#[derive(Clone, Debug)]
pub(crate) struct MatchNumber {
    pub value: String,
    pub token: Arc<()>,
    owner: usize,
    alternate: bool,
    paste: Option<Arc<()>>,
}

impl MatchNumber {
    pub(super) fn owns(&self, terminal: &TerminalState, session: usize) -> bool {
        self.owner == session && self.alternate == terminal.is_alt_buffer_active()
    }

    pub(crate) fn edit(&mut self, value: &str) {
        self.paste = None;
        // Keep one extra character. An overlong paste, embedded line break
        // or invisible mark must never turn into a different valid number.
        self.value = value
            .chars()
            .take(MATCH_NUMBER_DIGITS + 1)
            .map(|ch| match ch {
                '0'..='9' | '０'..='９' => ch,
                _ => '?',
            })
            .collect();
    }

    pub(crate) fn push(&mut self, text: &str) {
        let mut value = self.value.clone();
        value.extend(text.chars().take(MATCH_NUMBER_DIGITS + 1));
        self.edit(&value);
    }

    pub(crate) fn pop(&mut self) {
        self.paste = None;
        self.value.pop();
    }

    pub(crate) fn parsed(&self, count: usize) -> Option<usize> {
        if self.paste.is_some() {
            return None;
        }
        parse_match_number(&self.value, count)
    }

    pub(crate) fn begin_paste(&mut self) -> Arc<()> {
        let token = Arc::new(());
        self.paste = Some(token.clone());
        token
    }

    pub(crate) fn finish_paste(&mut self, token: &Arc<()>, text: Option<&str>) -> bool {
        if !self.paste.as_ref().is_some_and(|p| Arc::ptr_eq(p, token)) {
            return false;
        }
        self.paste = None;
        if let Some(text) = text {
            self.push(text);
        }
        true
    }
}

impl SearchState {
    pub(crate) fn open_number(
        &mut self,
        terminal: &TerminalState,
        dirty: &mut bool,
        session: usize,
    ) -> bool {
        if self.number.is_some()
            || !self.can_present(session, false)
            || !self
                .copy_source
                .is_some_and(|source| source.same_screen(terminal))
        {
            return false;
        }
        if *dirty || self.copy_source != Some(CopySource::capture(terminal)) {
            self.refresh_matches(terminal, session, true);
            *dirty = false;
        }
        if self.matches.len() < 2 {
            return false;
        }
        self.copy_identity = Arc::new(());
        self.number = Some(MatchNumber {
            owner: session,
            alternate: terminal.is_alt_buffer_active(),
            token: Arc::new(()),
            value: String::new(),
            paste: None,
        });
        true
    }

    pub(crate) fn submit_number(
        &mut self,
        terminal: &TerminalState,
        dirty: &mut bool,
        session: usize,
    ) -> bool {
        if !self.can_present(session, false)
            || !self
                .number
                .as_ref()
                .is_some_and(|number| number.owns(terminal, session))
        {
            self.number = None;
            return false;
        }
        if *dirty || self.copy_source != Some(CopySource::capture(terminal)) {
            self.refresh_matches(terminal, session, true);
            *dirty = false;
        }
        let Some(number) = self
            .number
            .as_ref()
            .and_then(|draft| draft.parsed(self.matches.len()))
        else {
            return false;
        };
        self.number = None;
        self.current_match_index = number - 1;
        self.navigation_pending = false;
        self.remember_current_match(terminal);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{FindCopy, FindMove};

    fn fixture() -> (TerminalState, SearchState) {
        let mut terminal = TerminalState::new(40, 4);
        terminal.process_batch("甲Tag tag\r\nTAG\r\nTag".as_bytes());
        let mut state = SearchState::new();
        state.toggle();
        assert!(state.set_query("tag"));
        state.refresh_matches(&terminal, 7, false);
        assert!(state.open_number(&terminal, &mut false, 7));
        (terminal, state)
    }

    #[test]
    fn find_number_selects_the_exact_occurrence_and_retains_query_and_copy_targets() {
        let (terminal, mut state) = fixture();
        let hits = state.matches.clone();
        state.preview_without_navigation();
        for (value, index) in [("２", 1), ("3", 2), ("０4", 3), ("1", 0)] {
            let previous = state.current_match();
            state.number.as_mut().unwrap().edit(value);
            state.navigate(&terminal, &mut false, 7, FindMove::Next);
            assert_eq!(state.current_match(), previous);
            assert!(!state.can_copy(&terminal, 7, false));
            assert!(state.submit_number(&terminal, &mut false, 7));
            assert_eq!(state.current_match(), Some(hits[index]));
            assert!(state.number.is_none());
            let expected = ["Tag", "tag", "TAG", "Tag"][index];
            assert_eq!(
                state
                    .copy_text(&terminal, 7, false, FindCopy::Match)
                    .as_deref(),
                Ok(expected)
            );
            assert!(state.open_number(&terminal, &mut false, 7));
        }
        assert_eq!(state.query, "tag");
    }

    #[test]
    fn find_number_rejects_malformed_and_clipped_values_and_late_pastes() {
        let (terminal, mut state) = fixture();
        let initial = state.current_match();
        for invalid in [
            "",
            "0",
            "5",
            "１\n",
            "+2",
            "1\u{200b}",
            "000002",
            "００００２0",
            "00001\r",
        ] {
            state.number.as_mut().unwrap().edit(invalid);
            assert!(!state.submit_number(&terminal, &mut false, 7));
            assert_eq!(state.current_match(), initial);
        }
        let draft = state.number.as_mut().unwrap();
        draft.edit("2");
        let token = draft.begin_paste();
        assert_eq!(draft.parsed(4), None);
        draft.pop();
        assert!(!draft.finish_paste(&token, Some("4")));
        let token = draft.begin_paste();
        assert!(draft.finish_paste(&token, Some("３")));
        assert!(!draft.finish_paste(&token, Some("2")));
        assert_eq!(draft.parsed(4), Some(3));
        state.close();
        assert!(state.number.is_none());
    }

    #[test]
    fn find_number_rechecks_ranges_after_live_output_without_clamping() {
        let (mut terminal, mut state) = fixture();
        state.number.as_mut().unwrap().edit("4");
        terminal.process_batch(b"\r---");
        let mut dirty = true;
        assert!(!state.submit_number(&terminal, &mut dirty, 7));
        assert!(!dirty);
        assert_eq!(state.matches.len(), 3);
        assert_eq!(state.current_match_index, 0);
        state.number.as_mut().unwrap().edit("3");
        assert!(state.submit_number(&terminal, &mut dirty, 7));
        assert_eq!(state.current_match_index, 2);
        assert!(state.open_number(&terminal, &mut dirty, 7));
        terminal.process_batch(b"\x1b[Htag       \r\n---");
        assert!(!state.submit_number(&terminal, &mut dirty, 7));
        assert!(state.number.is_none());
    }

    #[test]
    fn find_number_cannot_migrate_after_a_session_mode_or_screen_change() {
        for change in 0..5 {
            let (mut terminal, mut state) = fixture();
            state.number.as_mut().unwrap().edit("2");
            let mut session = 7;
            match change {
                0 => session = 8,
                1 => state.toggle_case_sensitive(),
                2 => {
                    state.set_query("a");
                }
                3 => terminal.process_batch(b"\x1b[?1049h\x1b[Htag tag"),
                _ => state.invalidate_results(),
            }
            assert!(!state.submit_number(&terminal, &mut true, session));
            assert!(state.number.is_none());
            assert_eq!(state.current_match_index, 0);
        }
    }
}
