/// 搜索功能模块
use crate::review_text::{contains_spoofing_or_replacement, line_is_unsafe};
use crate::terminal::{Color, FindLine, RawRowId, SearchLine, TerminalCell, TerminalState};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::Arc;

#[path = "search/copy.rs"]
mod copy;
#[path = "search/number.rs"]
mod number;
pub(crate) use copy::FindCopy;
pub(crate) use number::MatchNumber;

pub(crate) use jterm_core::terminal_find::MAX_SEARCH_MATCHES;
pub(crate) const MAX_RETAINED_FIND_ROWS: usize = 8192;
pub(crate) const MAX_RETAINED_FIND_SOURCE_BYTES: usize = 8 * 1024 * 1024;
const MATCH_LIMIT_MESSAGE: &str = "Showing 20,000 matches (limit)";
/// One-line find query budget, matching block search and the overlay pickers
/// so a paste cannot compile an unbounded regex against scrollback.
pub(crate) const MAX_SEARCH_QUERY_BYTES: usize = jterm_core::workflows::MAX_PICKER_QUERY_BYTES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FindMode {
    use_regex: bool,
    case_sensitive: bool,
    whole_word: bool,
}

/// Compiled-regex cache slot. Held by `SearchState` so consecutive
/// `recompute_search` calls with the same pattern reuse the same `Regex`
/// instead of paying a fresh `RegexBuilder::build()` per keypress / PTY chunk.
/// Failed compilations are cached too, until the pattern or case mode changes.
#[derive(Clone, Debug)]
pub struct RegexCache {
    pattern: String,
    mode: FindMode,
    compiled: Result<Regex, String>,
}

/// 单个搜索匹配项
#[derive(Clone, Debug, Copy, PartialEq, Eq)]
pub struct SearchMatch {
    /// Absolute row in the terminal buffer (`scrollback + live grid`).
    pub line: usize,
    /// 列起始位置
    pub col_start: usize,
    /// 列结束位置（不含）
    pub col_end: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FindMove {
    Next,
    Previous,
    NextRow,
    PreviousRow,
    First,
    Last,
}

impl FindMove {
    pub(crate) fn step(previous: bool) -> Self {
        if previous {
            Self::Previous
        } else {
            Self::Next
        }
    }
}

pub(crate) struct FindFeedback<'a> {
    pub status: String,
    pub error: Option<&'a str>,
    pub can_navigate: bool,
}

/// 搜索功能的完整状态
#[derive(Clone, Debug)]
pub struct SearchState {
    /// 搜索面板是否打开
    pub is_open: bool,
    /// Keep a floating Find bar clear of its own active line. Hidden or
    /// transiently invalidated results leave the previous edge unchanged.
    pub(crate) panel_below: bool,

    /// Numbered jumps belong to the current query, pane and screen.
    pub(crate) number: Option<MatchNumber>,

    /// 搜索输入框中的文本
    pub query: String,

    /// 是否使用正则表达式模式
    pub use_regex: bool,

    /// 是否大小写敏感
    pub case_sensitive: bool,

    /// 只匹配前后都不紧邻 Unicode 单词字符的文本
    pub whole_word: bool,

    /// 所有匹配项的列表
    pub matches: Vec<SearchMatch>,
    /// Distinct physical rows represented in this bounded result set.
    pub(crate) matching_rows: usize,

    /// 当前选中的匹配项索引
    pub current_match_index: usize,

    /// Owner of the cached raw-row coordinates; never persisted.
    results_session_id: Option<usize>,
    /// Absolute coordinates alone can name a different hit after history evicts.
    current_match_anchor: Option<(RawRowId, SearchMatch)>,

    /// 搜索历史队列（最近在前）
    pub history: VecDeque<SearchHistoryEntry>,

    /// 历史导航位置（None 表示在输入框，Some(i) 表示在历史第 i 项）
    pub history_nav_index: Option<usize>,

    /// Draft and mode flags to restore after navigating back out of history.
    history_draft: Option<(String, FindMode)>,

    /// 搜索错误消息（正则表达式编译错误等）
    pub error_message: Option<String>,

    /// Cached compiled regex; reused while pattern and matching mode are unchanged.
    pub regex_cache: Option<RegexCache>,
    pub(crate) coverage: Option<crate::terminal::RetainedFindWindow>,
    results_criteria: Option<(String, FindMode)>,
    navigation_pending: bool,
    query_rejected: bool,
    opening_paste: Option<Arc<()>>,
    copy_identity: Arc<()>,
    copy_source: Option<copy::CopySource>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchHistoryEntry {
    pub query: String,
    pub is_regex: bool,
    pub case_sensitive: bool,
    #[serde(default)]
    pub whole_word: bool,
    pub timestamp: String,
}

impl Default for SearchState {
    fn default() -> Self {
        Self::new()
    }
}

impl SearchState {
    fn mode(&self) -> FindMode {
        FindMode {
            use_regex: self.use_regex,
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
        }
    }

    fn results_for(&self, session_id: usize) -> bool {
        self.results_session_id == Some(session_id)
            && self
                .results_criteria
                .as_ref()
                .is_some_and(|(query, mode)| query == &self.query && *mode == self.mode())
    }

    /// Coordinates from before a PTY batch or pane switch can point at
    /// unrelated text while the debounced refresh is pending.
    pub(crate) fn can_present(&self, session_id: usize, dirty: bool) -> bool {
        self.is_open && !dirty && !self.query_suspended() && self.results_for(session_id)
    }

    /// Reuse the ordinary bounded search for both the timer and explicit navigation.
    pub(crate) fn refresh_matches(
        &mut self,
        terminal: &TerminalState,
        session_id: usize,
        preserve_match: bool,
    ) -> bool {
        if self.query_rejected {
            return false;
        }
        let criteria_changed = !self.results_for(session_id);
        if criteria_changed
            || self
                .number
                .as_ref()
                .is_some_and(|number| !number.owns(terminal, session_id))
        {
            self.number = None;
        }
        let selected = self.current_match_anchor.filter(|(_, found)| {
            !criteria_changed && preserve_match && self.current_match() == Some(*found)
        });
        // Delay even the metadata pass until the query is valid. Invalid
        // regex drafts should never inspect thousands of history rows.
        let mut window = terminal.retained_find_scope(MAX_RETAINED_FIND_ROWS);
        let lines = terminal.retained_find_lines(&mut window, MAX_RETAINED_FIND_SOURCE_BYTES);
        let (mut matches, error) =
            SearchEngine::search_with_mode(lines, &self.query, self.mode(), &mut self.regex_cache);
        // Spend the match budget on recent rows first, then present hits
        // in terminal order so Next and Previous keep their direction.
        for found in &mut matches {
            found.line = window.end - 1 - found.line;
        }
        matches.reverse();
        self.matching_rows = 0;
        for row in matches.chunk_by_mut(|left, right| left.line == right.line) {
            self.matching_rows += 1;
            row.reverse();
        }
        self.coverage = (!self.query.is_empty() && (error.is_none() || window.rows_visited != 0))
            .then_some(window);
        if criteria_changed {
            self.results_criteria = Some((self.query.clone(), self.mode()));
        }
        if matches.len() < 2 {
            self.number = None;
        }
        self.matches = matches;
        self.results_session_id = Some(session_id);
        self.set_error_message(error);
        let retained = selected.and_then(|(row, selected)| {
            let same_hit = |found: &SearchMatch| {
                found.col_start == selected.col_start
                    && found.col_end == selected.col_end
                    && terminal.raw_row_id_at_absolute(found.line) == Some(row)
            };
            if self
                .matches
                .get(self.current_match_index)
                .is_some_and(same_hit)
            {
                Some(self.current_match_index)
            } else {
                self.matches.iter().position(same_hit)
            }
        });
        self.current_match_index = retained.unwrap_or({
            if preserve_match || self.current_match_index >= self.matches.len() {
                0
            } else {
                self.current_match_index
            }
        });
        if selected.is_some() && retained.is_none() {
            // A timer refresh can lose the selected row between key presses.
            // Its fallback index is only a preview of the surviving results.
            self.navigation_pending = true;
        }
        self.copy_source = Some(copy::CopySource::capture(terminal));
        self.remember_current_match(terminal);
        retained.is_some()
    }

    /// A navigation press cannot wait for the live-search debounce tick.
    pub(crate) fn navigate(
        &mut self,
        terminal: &TerminalState,
        dirty: &mut bool,
        session_id: usize,
        movement: FindMove,
    ) {
        if self.query_suspended() || self.number.is_some() {
            return;
        }
        if *dirty || !self.results_for(session_id) {
            let retained = self.refresh_matches(terminal, session_id, true);
            *dirty = false;
            if !retained {
                self.navigation_pending = true;
            }
        }
        if self.matches.is_empty() {
            return;
        }
        use FindMove::*;
        match movement {
            First => self.current_match_index = 0,
            Last => self.current_match_index = self.matches.len() - 1,
            Next | NextRow if self.navigation_pending => self.current_match_index = 0,
            Previous if self.navigation_pending => {
                self.current_match_index = self.matches.len() - 1
            }
            Next => self.next_match(),
            Previous => self.prev_match(),
            NextRow | PreviousRow => {
                self.current_match_index = self.adjacent_row_start(movement == PreviousRow);
            }
        }
        self.navigation_pending = false;
        self.remember_current_match(terminal);
    }

    /// Both directions land on the first occurrence of a physical row.
    /// The sorted hit list already indexes rows, even for very dense regexes.
    fn adjacent_row_start(&self, previous: bool) -> usize {
        if self.matching_rows == 1 && !self.navigation_pending {
            return self.current_match_index;
        }
        let hits = &self.matches;
        let line = hits[self.current_match_index].line;
        if !previous {
            return hits.partition_point(|hit| hit.line <= line) % hits.len();
        }
        // A hidden preview has no active row yet. Start at the last row,
        // just as we do when wrapping past the first one.
        let end = if self.navigation_pending {
            hits.len()
        } else {
            hits.partition_point(|hit| hit.line < line)
        };
        let target = hits[end.checked_sub(1).unwrap_or(hits.len() - 1)].line;
        hits.partition_point(|hit| hit.line < target)
    }

    fn remember_current_match(&mut self, terminal: &TerminalState) {
        self.copy_identity = Arc::new(());
        self.current_match_anchor = self.current_match().and_then(|found| {
            terminal
                .raw_row_id_at_absolute(found.line)
                .map(|row| (row, found))
        });
    }

    #[cfg(test)]
    pub(crate) fn regex_memo_identity(&self) -> Option<usize> {
        self.regex_cache
            .as_ref()
            .map(|cache| cache.pattern.as_ptr() as usize)
    }

    pub(crate) fn preview_without_navigation(&mut self) {
        self.navigation_pending = true;
    }
    pub(crate) fn mark_revealed(&mut self) {
        self.navigation_pending = false;
    }

    pub(crate) fn invalidate_results(&mut self) {
        self.number = None;
        self.retire_copy();
        self.matches.clear();
        self.matching_rows = 0;
        self.coverage = None;
        self.results_session_id = None;
        self.results_criteria = None;
        self.current_match_anchor = None;
        self.current_match_index = 0;
        self.navigation_pending = true;
    }

    pub(crate) fn feedback(&self, dirty: bool, reveal_available: bool) -> FindFeedback<'_> {
        if self.opening_paste_pending() {
            return FindFeedback {
                status: "Pasting…".into(),
                error: None,
                can_navigate: false,
            };
        }
        if self.query_rejected {
            return FindFeedback {
                status: "Edit query to resume".to_owned(),
                error: self.error_message.as_deref(),
                can_navigate: false,
            };
        }
        if dirty
            && self.coverage.is_some()
            && !self.query.is_empty()
            && (self.error_message.is_none() || !self.matches.is_empty())
        {
            // Navigation performs an immediate refresh, even when no hits
            // were present before the latest output arrived.
            return FindFeedback {
                status: "Updating…".into(),
                error: None,
                can_navigate: true,
            };
        }
        let error = self
            .error_message
            .as_deref()
            .filter(|message| *message != MATCH_LIMIT_MESSAGE && !reveal_available);
        let summary = if let Some(error) = error {
            crate::review_text::find_error_summary(error).to_owned()
        } else if !self.matches.is_empty() {
            format!("{}/{}", self.current_match_index + 1, self.matches.len())
        } else if !self.query.is_empty() {
            "No matches".into()
        } else {
            String::new()
        };
        FindFeedback {
            status: self.coverage_status(summary),
            error,
            can_navigate: !self.matches.is_empty(),
        }
    }

    pub(crate) fn coverage_status(&self, mut ordinary: String) -> String {
        if !self.query.is_empty()
            && self.results_session_id.is_none()
            && self.error_message.is_none()
        {
            return "Search source unavailable".into();
        }
        // Preserve the current position even when capped. A location
        // diagnostic may have replaced the engine's match-limit warning.
        if self.matches.len() == MAX_SEARCH_MATCHES {
            ordinary.push_str(" (limit)");
        }
        if self.matching_rows > 0 && self.matching_rows < self.matches.len() {
            use std::fmt::Write;
            let rows = self.matching_rows;
            let unit = if rows == 1 { "row" } else { "rows" };
            let _ = write!(ordinary, " · {rows} {unit}");
        }
        let Some(coverage) = self
            .coverage
            .as_ref()
            .filter(|coverage| coverage.partial() || coverage.rows_visited < coverage.rows())
        else {
            return ordinary;
        };
        if self.error_message.is_some() && self.matches.is_empty() {
            return ordinary;
        }
        let base = if self.matches.is_empty() && !self.query.is_empty() {
            "No matches in search scope".to_string()
        } else {
            ordinary
        };
        format!(
            "{base} · Partial: latest {} of {} rows",
            coverage.rows_visited, coverage.total_rows
        )
    }

    /// 创建新的搜索状态
    pub fn new() -> Self {
        Self {
            is_open: false,
            number: None,
            panel_below: false,
            query: String::new(),
            use_regex: false,
            case_sensitive: false,
            whole_word: false,
            matches: Vec::new(),
            matching_rows: 0,
            current_match_index: 0,
            results_session_id: None,
            current_match_anchor: None,
            history: VecDeque::new(),
            history_nav_index: None,
            history_draft: None,
            error_message: None,
            regex_cache: None,
            coverage: None,
            results_criteria: None,
            navigation_pending: false,
            query_rejected: false,
            opening_paste: None,
            copy_identity: Arc::new(()),
            copy_source: None,
        }
    }

    /// 打开或关闭搜索面板
    pub fn toggle(&mut self) {
        self.is_open = !self.is_open;
        if !self.is_open {
            self.close();
        }
    }

    /// 关闭搜索面板
    pub fn close(&mut self) {
        self.is_open = false;
        self.number = None;
        self.panel_below = false;
        self.opening_paste = None;
        self.retire_copy();
        if self.query_rejected {
            self.query_rejected = false;
            self.error_message = None;
        } else {
            self.save_to_history();
        }
        self.history_nav_index = None;
        self.history_draft = None;
    }

    pub(crate) fn query_rejected(&self) -> bool {
        self.query_rejected
    }

    fn query_suspended(&self) -> bool {
        self.query_rejected || self.opening_paste_pending()
    }

    // A paste can arrive before the newly opened text input has focus.
    // Keep PTY refreshes live but suspend actions on the previous query
    // until the latest clipboard read returns or the user edits the draft.
    pub(crate) fn begin_opening_paste(&mut self) -> Arc<()> {
        let token = Arc::new(());
        if self.is_open {
            self.opening_paste = Some(token.clone());
            self.copy_identity = Arc::new(());
        }
        token
    }

    pub(crate) fn opening_paste_pending(&self) -> bool {
        self.opening_paste.is_some()
    }

    pub(crate) fn cancel_opening_paste(&mut self) {
        self.opening_paste = None;
    }

    pub(crate) fn finish_opening_paste(&mut self, token: &Arc<()>, value: Option<String>) -> bool {
        if !self.is_open
            || !self
                .opening_paste
                .as_ref()
                .is_some_and(|pending| Arc::ptr_eq(pending, token))
        {
            return false;
        }
        self.cancel_opening_paste();
        if let Some(text) = value.filter(|text| !text.is_empty()) {
            self.set_query(text);
        }
        true
    }

    // Preserve the editor and its last highlight, but never turn an unsafe
    // paste into a joined or shortened query with a different copy target.
    fn reject_query(&mut self, reason: &'static str) -> bool {
        self.cancel_opening_paste();
        self.retire_copy();
        self.query_rejected = true;
        self.error_message = Some(reason.to_owned());
        false
    }

    pub fn set_query(&mut self, query: impl Into<String>) -> bool {
        self.number = None;
        self.cancel_opening_paste();
        let query = query.into();
        if query.len() > MAX_SEARCH_QUERY_BYTES {
            return self.reject_query("Query too long and was not saved");
        }
        if line_is_unsafe(&query) {
            return self.reject_query(
                "Query contains control or visual-spoofing characters and was not saved",
            );
        }
        self.query_rejected = false;
        if self.query == query {
            self.error_message = None;
            return true;
        }
        self.query = query;
        self.history_draft = None;
        self.history_nav_index = None;
        self.current_match_index = 0;
        self.error_message = None;
        true
    }

    /// Append typed text. Returns whether the stored query changed.
    pub fn push_query_text(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        if text.len() > MAX_SEARCH_QUERY_BYTES.saturating_sub(self.query.len()) {
            return self.reject_query("Query too long and was not saved");
        }
        let mut query = self.query.clone();
        query.push_str(text);
        self.set_query(query)
    }

    /// Delete the last character of the query. Returns whether anything was
    /// deleted.
    pub fn backspace(&mut self) -> bool {
        self.cancel_opening_paste();
        if self.query.pop().is_none() && !self.query_rejected {
            return false;
        }
        self.query_rejected = false;
        self.error_message = None;
        self.history_nav_index = None;
        self.history_draft = None;
        self.current_match_index = 0;
        true
    }

    /// 获取当前匹配项（如果有）
    pub fn current_match(&self) -> Option<SearchMatch> {
        if self.matches.is_empty() {
            None
        } else {
            Some(self.matches[self.current_match_index % self.matches.len()])
        }
    }

    /// 移动到下一个匹配项
    pub fn next_match(&mut self) {
        if !self.query_suspended() && !self.matches.is_empty() {
            self.current_match_index = (self.current_match_index + 1) % self.matches.len();
        }
    }

    /// 移动到上一个匹配项
    pub fn prev_match(&mut self) {
        if !self.query_suspended() && !self.matches.is_empty() {
            self.current_match_index = if self.current_match_index == 0 {
                self.matches.len() - 1
            } else {
                self.current_match_index - 1
            };
        }
    }

    /// 切换大小写敏感
    pub fn toggle_case_sensitive(&mut self) {
        self.case_sensitive = !self.case_sensitive;
        self.mode_changed();
    }

    pub fn toggle_whole_word(&mut self) {
        self.whole_word = !self.whole_word;
        self.mode_changed();
    }

    /// 切换正则表达式模式
    pub fn toggle_regex(&mut self) {
        self.use_regex = !self.use_regex;
        self.mode_changed();
    }

    fn mode_changed(&mut self) {
        self.cancel_opening_paste();
        if self.query_rejected {
            return;
        }
        self.history_nav_index = None;
        self.history_draft = None;
        self.current_match_index = 0;
        self.error_message = None;
    }

    /// Find-bar diagnostic: regex compile failures quote the draft.
    pub fn set_error_message(&mut self, error: Option<String>) {
        self.error_message = error.map(crate::review_text::bound_query_error);
    }

    /// 保存当前搜索词到历史
    fn save_to_history(&mut self) {
        if self.query.is_empty() {
            return;
        }

        // 检查重复
        if self.history.front().is_some_and(|entry| {
            entry.query == self.query
                && entry.is_regex == self.use_regex
                && entry.case_sensitive == self.case_sensitive
                && entry.whole_word == self.whole_word
        }) {
            return;
        }

        self.history.push_front(SearchHistoryEntry {
            query: self.query.clone(),
            is_regex: self.use_regex,
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| format!("{}", d.as_secs()))
                .unwrap_or_else(|_| "unknown".to_string()),
        });

        // 限制历史大小
        while self.history.len() > 50 {
            self.history.pop_back();
        }
    }

    /// 从历史中加载前一条
    pub fn history_prev(&mut self) {
        self.cancel_opening_paste();
        if self.history.is_empty() {
            return;
        }

        let next = match self.history_nav_index {
            Some(idx) if idx + 1 < self.history.len() => idx + 1,
            None => 0,
            _ => return,
        };
        self.restore_history_entry(next);
    }

    /// 从历史中加载后一条
    pub fn history_next(&mut self) {
        self.cancel_opening_paste();
        if let Some(idx) = self.history_nav_index {
            if idx > 0 {
                self.restore_history_entry(idx - 1);
            } else {
                self.history_nav_index = None;
                self.query_rejected = false;
                if let Some((query, mode)) = self.history_draft.take() {
                    self.query = query;
                    self.use_regex = mode.use_regex;
                    self.case_sensitive = mode.case_sensitive;
                    self.whole_word = mode.whole_word;
                } else {
                    self.query.clear();
                }
                self.current_match_index = 0;
                self.error_message = None;
            }
        }
    }

    fn restore_history_entry(&mut self, idx: usize) {
        let Some(entry) = self.history.get(idx) else {
            return;
        };
        if entry.query.len() > MAX_SEARCH_QUERY_BYTES || line_is_unsafe(&entry.query) {
            self.reject_query("Query too long or unsafe and was not restored");
            return;
        }
        let query = entry.query.clone();
        let use_regex = entry.is_regex;
        let case_sensitive = entry.case_sensitive;
        let whole_word = entry.whole_word;
        self.query_rejected = false;
        if self.history_nav_index.is_none() {
            self.history_draft = Some((self.query.clone(), self.mode()));
        }
        self.query = query;
        self.use_regex = use_regex;
        self.case_sensitive = case_sensitive;
        self.whole_word = whole_word;
        self.history_nav_index = Some(idx);
        self.current_match_index = 0;
        self.error_message = None;
    }
}

/// Per-query scratch only: no text or cell cache survives a search. Between
/// rows, retain at most 64 KiB of text and 64 KiB of column spans. A larger
/// row is processed normally, then its oversized buffers are released before
/// the next row (or when this search returns). Compressed rows are limited to
/// u16::MAX cells. Budget-eligible compressed rows avoid a full cell vector;
/// oversized rows retain the original bulk decode/search path.
#[derive(Default)]
struct SearchScratch {
    text: String,
    columns: Vec<(usize, usize)>,
    meaningful_text_len: usize,
    meaningful_columns_len: usize,
}

/// Plain, narrow text only needs an explicit map when a fold expands.
#[derive(Clone, Copy)]
struct SearchRow<'a> {
    text: &'a str,
    columns: &'a [(usize, usize)],
}

impl SearchRow<'_> {
    fn span_at(&self, index: usize) -> Option<(usize, usize)> {
        if self.columns.is_empty() {
            Some((index, index + 1))
        } else {
            self.columns.get(index).copied()
        }
    }

    /// A regex like `.` can match several scalars of a single displayed
    /// grapheme. Navigate each physical span once, before applying the cap.
    fn record(
        &self,
        line: usize,
        start: usize,
        end: usize,
        matches: &mut Vec<SearchMatch>,
    ) -> bool {
        let (Some((col_start, _)), Some((_, col_end))) =
            (self.span_at(start), self.span_at(end - 1))
        else {
            return false;
        };
        let found = SearchMatch {
            line,
            col_start,
            col_end,
        };
        if matches.last() != Some(&found) {
            matches.push(found);
        }
        matches.len() >= MAX_SEARCH_MATCHES
    }
}

// Observe actual capacities without a global allocator or cross-test interference.
// Only the row-boundary regression enables this thread-local test hook.
#[cfg(test)]
thread_local! {
    static OBSERVED_SEARCH_SCRATCH: std::cell::Cell<Option<(usize, usize)>> = const {
        std::cell::Cell::new(None)
    };
}

impl SearchScratch {
    const MAX_TEXT_CAPACITY: usize = 64 * 1024;
    const MAX_COLUMN_CAPACITY: usize = (64 * 1024) / std::mem::size_of::<(usize, usize)>();

    #[cfg(test)]
    fn observe_capacities(&self) {
        OBSERVED_SEARCH_SCRATCH.with(|observed| {
            if observed.get().is_some() {
                observed.set(Some((self.text.capacity(), self.columns.capacity())));
            }
        });
    }

    fn release_oversized(&mut self) {
        if self.text.capacity() > Self::MAX_TEXT_CAPACITY {
            self.text = String::new();
        }
        if self.columns.capacity() > Self::MAX_COLUMN_CAPACITY {
            self.columns = Vec::new();
        }
        #[cfg(test)]
        self.observe_capacities();
    }

    fn clear(&mut self) {
        self.release_oversized();
        self.text.clear();
        self.columns.clear();
        self.meaningful_text_len = 0;
        self.meaningful_columns_len = 0;
    }

    // Plain history occupies one column per original scalar. Only an
    // expanding lowercase mapping needs explicit spans (e.g. İ → i + dot).
    fn fold_plain_text(&mut self, text: &str) {
        self.clear();
        if text.is_ascii() {
            self.text.push_str(text);
            self.text.make_ascii_lowercase();
            return;
        }
        self.text.reserve(text.len());
        for (column, ch) in text.chars().enumerate() {
            let lower = ch.to_lowercase();
            if self.columns.is_empty() && lower.len() == 1 {
                self.text.extend(lower);
                continue;
            }
            if self.columns.is_empty() {
                self.columns.extend((0..column).map(|i| (i, i + 1)));
            }
            for scalar in lower {
                self.text.push(scalar);
                self.columns.push((column, column + 1));
            }
        }
    }

    #[inline]
    fn push(&mut self, column: usize, cell: TerminalCell, fold_case: bool) {
        if !cell.flags.wide_continuation() {
            let end = column + usize::from(cell.flags.wide()) + 1;
            self.push_scalar(cell.character, (column, end), fold_case);
        }
    }

    #[inline]
    fn push_scalar(&mut self, ch: char, span: (usize, usize), fold_case: bool) {
        if fold_case && !ch.is_ascii() {
            for lower in ch.to_lowercase() {
                self.text.push(lower);
                self.columns.push(span);
            }
        } else {
            self.text.push(if fold_case {
                ch.to_ascii_lowercase()
            } else {
                ch
            });
            self.columns.push(span);
        }
    }

    // Style-only and hyperlink-only trailing spaces are unsearchable.
    fn meaningful(cell: &TerminalCell) -> bool {
        cell.character != ' '
            || cell.background != Color::Default
            || cell.foreground != Color::Default
            || cell.flags.wide()
            || cell.flags.wide_continuation()
    }

    fn find_row<'a>(&'a mut self, line: &'a FindLine<'_>, fold_case: bool) -> SearchRow<'a> {
        match line {
            FindLine::Scalar(line) => self.row(line, fold_case),
            FindLine::Rich(row) => {
                self.clear();
                // Use the engine's committed cell spans, even when the glyph
                // has multiple scalars or a different Unicode display width.
                for glyph in row.graphemes() {
                    let span = (glyph.column, glyph.column + glyph.cells.len());
                    for ch in glyph.text().chars() {
                        self.push_scalar(ch, span, fold_case);
                    }
                    if glyph.text() != " " || glyph.cells.iter().any(Self::meaningful) {
                        self.meaningful_text_len = self.text.len();
                        self.meaningful_columns_len = self.columns.len();
                    }
                }
                self.text.truncate(self.meaningful_text_len);
                self.columns.truncate(self.meaningful_columns_len);
                SearchRow {
                    text: &self.text,
                    columns: &self.columns,
                }
            }
        }
    }

    fn row<'a>(&'a mut self, line: &'a SearchLine<'_>, fold_case: bool) -> SearchRow<'a> {
        match line {
            SearchLine::Text(text) if !fold_case => return SearchRow { text, columns: &[] },
            SearchLine::Text(text) => self.fold_plain_text(text),
            SearchLine::Scrollback(line) => self.scrollback(line, fold_case),
            SearchLine::Cells(cells) => {
                // Reuse the same bounded buffers for live and bulk-decoded rows.
                // Trim first so a wide, nearly empty grid stays cheap.
                self.clear();
                let len = cells
                    .iter()
                    .rposition(Self::meaningful)
                    .map_or(0, |i| i + 1);
                self.text.reserve(len);
                self.columns.reserve(len);
                for (column, &cell) in cells[..len].iter().enumerate() {
                    self.push(column, cell, fold_case);
                }
            }
        }
        SearchRow {
            text: &self.text,
            columns: &self.columns,
        }
    }

    fn scrollback(&mut self, line: &crate::terminal::ScrollbackLine, fold_case: bool) {
        self.clear();
        // Reserve once even for an oversized row whose buffers were released.
        // Unicode lowercase expansions can still grow the span vector.
        let columns = line.columns();
        self.text.reserve(columns);
        self.columns.reserve(columns);
        line.visit_search_cells(|column, cell| {
            self.push(column, cell, fold_case);
            if Self::meaningful(&cell) {
                self.meaningful_text_len = self.text.len();
                self.meaningful_columns_len = self.columns.len();
            }
        });
        self.text.truncate(self.meaningful_text_len);
        self.columns.truncate(self.meaningful_columns_len);
        #[cfg(test)]
        self.observe_capacities();
    }
}

/// Consecutive byte-identical overlaps or adjacent hits give a period.
/// If the next suffix repeats, the whole interval is identical, including
/// the lack of an earlier hit. Fall back to the matcher at any gap.
/// Only nonempty literals have this property. In particular, a folded
/// equivalent with different bytes must go through the ordinary matcher.
fn visit_overlapping_literals(
    text: &str,
    mut find: impl FnMut(usize) -> Option<std::ops::Range<usize>>,
    mut visit: impl FnMut(usize) -> bool,
) -> bool {
    let mut previous = 0..0;
    let mut offset = 0;
    while let Some(mut found) = find(offset) {
        debug_assert!(!found.is_empty());
        if visit(found.start) {
            return true;
        }
        if found.start <= previous.end && text[previous.clone()] == text[found.clone()] {
            let period = found.start - previous.start;
            while text[found.end..].starts_with(&text[found.end - period..found.end]) {
                found.start += period;
                found.end += period;
                if visit(found.start) {
                    return true;
                }
            }
        }
        offset = text.ceil_char_boundary(found.start + 1);
        previous = found;
    }
    false
}

/// On long rows, rule out exact matches cheaply if their last byte
/// never occurs. Short rows generally cost less to search directly.
fn may_contain_literal_bytes(text: &str, query: &str) -> bool {
    const PREFILTER_BYTES: usize = 256;
    let Some(last) = query.as_bytes().last() else {
        return false;
    };
    text.len() >= query.len()
        && (text.len() < PREFILTER_BYTES
            || query.len() == 1
            || text.as_bytes()[query.len() - 1..].contains(last))
}

/// Share word boundaries between Find and command block search, while
/// letting each caller keep its own case sensitivity and compiler budget.
pub(crate) fn compile_search_regex(
    pattern: &str,
    whole_word: bool,
    build: impl Fn(&str) -> Result<Regex, regex::Error>,
) -> Result<Regex, regex::Error> {
    if !whole_word {
        return build(pattern);
    }

    // Keep grouping errors in the draft from closing our wrapper. The
    // boundaries belong inside the matcher so alternatives can backtrack
    // and rejected candidates cannot consume a later valid match.
    if pattern.contains(')') {
        build(pattern)?;
    }
    let wrapped = |ending: &str| format!(r"\b{{start-half}}(?:{pattern}{ending})\b{{end-half}}");
    match build(&wrapped("")) {
        // A trailing free-spacing comment can swallow the closing group.
        Err(regex::Error::Syntax(_)) if pattern.contains('#') => {
            build(pattern)?;
            build(&wrapped("\n"))
        }
        result => result,
    }
}

/// 搜索引擎（用于在可见网格中进行搜索）
pub struct SearchEngine;

impl SearchEngine {
    /// 在网格中搜索文本
    #[cfg(test)]
    pub fn search(
        grid: &[Vec<TerminalCell>],
        query: &str,
        use_regex: bool,
        case_sensitive: bool,
        regex_cache: &mut Option<RegexCache>,
    ) -> (Vec<SearchMatch>, Option<String>) {
        Self::search_lines(
            grid.iter()
                .map(|line| SearchLine::Cells(Cow::Borrowed(line.as_slice()))),
            query,
            use_regex,
            case_sensitive,
            regex_cache,
        )
    }

    #[cfg(test)]
    pub fn search_lines<'a>(
        lines: impl IntoIterator<Item = SearchLine<'a>>,
        query: &str,
        use_regex: bool,
        case_sensitive: bool,
        regex_cache: &mut Option<RegexCache>,
    ) -> (Vec<SearchMatch>, Option<String>) {
        Self::search_with_mode(
            lines,
            query,
            FindMode {
                use_regex,
                case_sensitive,
                whole_word: false,
            },
            regex_cache,
        )
    }

    /// Search an arbitrary terminal buffer without first cloning every row.
    /// Plain scrollback rows arrive as borrowed text with an identity
    /// character→column map; budget-eligible styled history is streamed, wider
    /// history uses bulk decoding, and live rows borrow their cells. Match row
    /// indices follow iterator order.
    fn search_with_mode<'a>(
        lines: impl IntoIterator<Item = impl Into<FindLine<'a>>>,
        query: &str,
        mode: FindMode,
        regex_cache: &mut Option<RegexCache>,
    ) -> (Vec<SearchMatch>, Option<String>) {
        if query.is_empty() {
            return (Vec::new(), None);
        }
        if contains_spoofing_or_replacement(query) {
            return (
                Vec::new(),
                Some(crate::review_text::bound_query_error(
                    "Query contains control or visual-spoofing characters",
                )),
            );
        }

        let lines = lines.into_iter().map(Into::into);
        if mode.use_regex {
            Self::search_regex(lines, query, mode, regex_cache)
        } else {
            let (matches, truncated) = Self::search_plaintext(lines, query, mode);
            (matches, truncated.then(|| MATCH_LIMIT_MESSAGE.to_string()))
        }
    }

    /// 普通文本搜索
    fn search_plaintext<'a>(
        lines: impl IntoIterator<Item = FindLine<'a>>,
        query: &str,
        mode: FindMode,
    ) -> (Vec<SearchMatch>, bool) {
        let mut matches = Vec::new();
        let mut truncated = false;

        let search_query = if mode.case_sensitive {
            query.to_string()
        } else {
            // Match the per-scalar folding used by live cells and history.
            // str::to_lowercase applies contextual final-sigma rules that
            // char::to_lowercase does not, so even an identical query can miss.
            query.chars().flat_map(char::to_lowercase).collect()
        };

        let query_chars = search_query.chars().count();
        let mut scratch = SearchScratch::default();
        'lines: for (line_idx, line) in lines.into_iter().enumerate() {
            let hit_cap = Self::collect_plaintext_line(
                line_idx,
                scratch.find_row(&line, !mode.case_sensitive),
                &search_query,
                query_chars,
                mode.whole_word,
                &mut matches,
            );
            // Release large rows even when the next row is plain or live.
            scratch.release_oversized();
            if hit_cap {
                truncated = true;
                break 'lines;
            }
        }

        (matches, truncated)
    }

    /// Find every occurrence of `search_query` in one row's text, mapping the
    /// matched character span back to terminal cells through `span_at`.
    /// Returns true when the match cap stopped the scan inside this row.
    fn collect_plaintext_line(
        line_idx: usize,
        row: SearchRow<'_>,
        search_query: &str,
        query_chars: usize,
        whole_word: bool,
        matches: &mut Vec<SearchMatch>,
    ) -> bool {
        let search_line = row.text;
        // Both inputs are already folded in case-insensitive mode.
        if !may_contain_literal_bytes(search_line, search_query) {
            return false;
        }
        let mut start_byte = 0;
        let mut start_char = 0;
        visit_overlapping_literals(
            search_line,
            |offset| {
                let start = offset + search_line[offset..].find(search_query)?;
                Some(start..start + search_query.len())
            },
            |match_byte| {
                // Reject before counting against the hit cap. A later overlapping
                // candidate may still have valid boundaries (e.g. "--" in "x---").
                if whole_word
                    && !crate::search_replace::is_whole_word(
                        search_line,
                        match_byte,
                        match_byte + search_query.len(),
                    )
                {
                    return false;
                }
                // Count only the new gap. Recounting the whole prefix for every
                // match makes column mapping quadratic on densely matching rows.
                let char_start = start_char + search_line[start_byte..match_byte].chars().count();
                let char_end = char_start + query_chars;
                start_byte = search_line.ceil_char_boundary(match_byte + 1);
                start_char = char_start + 1;
                row.record(line_idx, char_start, char_end, matches)
            },
        )
    }

    fn compile_regex(pattern: &str, mode: FindMode) -> Result<Regex, regex::Error> {
        let build = |expr: &str| {
            RegexBuilder::new(expr)
                .case_insensitive(!mode.case_sensitive)
                .build()
        };
        compile_search_regex(pattern, mode.whole_word, build)
    }

    /// 正则表达式搜索
    fn search_regex<'a>(
        lines: impl IntoIterator<Item = FindLine<'a>>,
        pattern: &str,
        mode: FindMode,
        cache: &mut Option<RegexCache>,
    ) -> (Vec<SearchMatch>, Option<String>) {
        if cache
            .as_ref()
            .is_none_or(|c| c.pattern != pattern || c.mode != mode)
        {
            *cache = Some(RegexCache {
                pattern: pattern.to_string(),
                mode,
                compiled: Self::compile_regex(pattern, mode)
                    .map_err(crate::review_text::safe_regex_error),
            });
        }
        // Invalid drafts are common while typing. Cache failures too so each
        // PTY refresh does not compile the same invalid expression again.
        let regex = match &cache.as_ref().unwrap().compiled {
            Ok(regex) => regex,
            Err(error) => return (Vec::new(), Some(error.clone())),
        };
        let mut matches = Vec::new();
        let mut truncated = false;

        let mut scratch = SearchScratch::default();
        'lines: for (line_idx, line) in lines.into_iter().enumerate() {
            let hit_cap = Self::collect_regex_line(
                line_idx,
                scratch.find_row(&line, false),
                regex,
                &mut matches,
            );
            // Release large rows even when the next row is plain or live.
            scratch.release_oversized();
            if hit_cap {
                truncated = true;
                break 'lines;
            }
        }

        (matches, truncated.then(|| MATCH_LIMIT_MESSAGE.to_string()))
    }

    /// Find every regex match in one row's text, mapping the matched
    /// character span back to terminal cells through `span_at`. Returns true
    /// when the match cap stopped the scan inside this row.
    fn collect_regex_line(
        line_idx: usize,
        row: SearchRow<'_>,
        regex: &Regex,
        matches: &mut Vec<SearchMatch>,
    ) -> bool {
        let line_str = row.text;
        let mut previous_byte = 0;
        let mut previous_char = 0;
        for mat in regex.find_iter(line_str) {
            if mat.is_empty() {
                continue;
            }
            // Regex matches do not overlap; each character in the row needs
            // to be counted at most once, including gaps between matches.
            let char_start = previous_char + line_str[previous_byte..mat.start()].chars().count();
            let char_end = char_start + mat.as_str().chars().count();
            previous_byte = mat.end();
            previous_char = char_end;
            if row.record(line_idx, char_start, char_end, matches) {
                return true;
            }
        }
        false
    }

    /// Case-fold borrowed plain text, keeping the identity character→column
    /// map: fold expansions (e.g. `İ` → `i` + combining dot) still point at
    /// their source cell, exactly like the per-cell fold below.
    #[cfg(test)] // Independent reference for the sparse mapping above.
    fn fold_plain_text(text: &str) -> (String, Vec<(usize, usize)>) {
        let mut folded = String::with_capacity(text.len());
        let mut columns = Vec::with_capacity(text.len());
        for (column, ch) in text.chars().enumerate() {
            for lower in ch.to_lowercase() {
                folded.push(lower);
                columns.push((column, column + 1));
            }
        }
        (folded, columns)
    }

    #[cfg(test)] // Independent reference for streamed and live rows.
    /// Build searchable text and a character-to-cell mapping. Wide-character
    /// continuation placeholders are skipped so adjacent CJK text stays
    /// searchable. Case-fold expansions retain the source cell span.
    fn line_text_and_columns(
        line: &[TerminalCell],
        fold_case: bool,
    ) -> (String, Vec<(usize, usize)>) {
        // Ignore structural row padding so a query such as a single space cannot
        // turn a 100k×1024 buffer into tens of millions of meaningless hits.
        let meaningful_len = line
            .iter()
            .rposition(|cell| {
                cell.character != ' '
                    || cell.background != Color::Default
                    || cell.foreground != Color::Default
                    || cell.flags.wide()
                    || cell.flags.wide_continuation()
            })
            .map_or(0, |index| index + 1);
        let line = &line[..meaningful_len];
        let mut text = String::with_capacity(line.len());
        let mut columns = Vec::with_capacity(line.len());
        for (column, cell) in line.iter().enumerate() {
            if cell.flags.wide_continuation() {
                continue;
            }
            let end = column + usize::from(cell.flags.wide()) + 1;
            if fold_case {
                for ch in cell.character.to_lowercase() {
                    text.push(ch);
                    columns.push((column, end));
                }
            } else {
                text.push(cell.character);
                columns.push((column, end));
            }
        }
        (text, columns)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn closing_find_restores_the_default_overlay_position() {
        let mut state = super::SearchState::new();
        state.is_open = true;
        state.panel_below = true;
        state.close();
        assert!(!state.panel_below);
    }

    #[test]
    fn dense_overlaps_reuse_the_suffix_and_resume_after_a_gap() {
        for (unit, repeats) in [("界", 1), ("ab", 1), ("界", 64), ("ab", 64), ("🙂x", 64)] {
            let text = format!("{}◇{}", unit.repeat(256), unit.repeat(256));
            let query = unit.repeat(repeats);
            let mut probes = 0;
            let mut starts = Vec::new();
            let stopped = visit_overlapping_literals(
                &text,
                |offset| {
                    probes += 1;
                    let start = offset + text[offset..].find(&query)?;
                    Some(start..start + query.len())
                },
                |start| {
                    starts.push(start);
                    false
                },
            );
            assert!(!stopped);
            let expected: Vec<_> = text
                .char_indices()
                .filter_map(|(byte, _)| text[byte..].starts_with(&query).then_some(byte))
                .collect();
            assert_eq!(starts, expected);
            // Two probes per run and one final miss.
            assert_eq!(probes, 5);
        }
    }

    #[test]
    fn whole_words_respect_unicode_punctuation_and_overlapping_candidates() {
        for (line, query, start, end) in [
            ("x---", "--", 2, 4),
            ("x--help --help2 --help", "--help", 16, 22),
            ("C++v C++", "C++", 5, 8),
            ("界2 界_ _界 [界]", "界", 10, 11),
            ("cafe\u{301} cafe", "cafe", 6, 10),
            ("e\u{203f} ٣e Ée e", "e", 9, 10),
        ] {
            for use_regex in [false, true] {
                let query = if use_regex {
                    regex::escape(query)
                } else {
                    query.to_owned()
                };
                let (matches, error) = SearchEngine::search_with_mode(
                    [SearchLine::Text(line)],
                    &query,
                    FindMode {
                        use_regex,
                        case_sensitive: false,
                        whole_word: true,
                    },
                    &mut None,
                );
                assert!(error.is_none());
                assert_eq!(
                    matches,
                    [SearchMatch {
                        line: 0,
                        col_start: start,
                        col_end: end
                    }],
                    "{line:?}, regex={use_regex}"
                );
            }
        }
    }

    #[test]
    fn whole_words_keep_live_and_retained_cell_columns_and_regex_cache_in_sync() {
        let mut terminal = TerminalState::new(32, 3);
        terminal.process_input("界中 中! İ x".as_bytes());
        let mut state = SearchState::new();
        state.toggle();
        for history in [false, true] {
            if history {
                terminal.process_input(b"\r\n\r\n\r\n");
                assert!(matches!(
                    terminal.search_lines().next(),
                    Some(SearchLine::Scrollback(_))
                ));
            }
            for regex in [false, true] {
                state.use_regex = regex;
                state.set_query("中");
                state.refresh_matches(&terminal, 1, false);
                assert_eq!(state.matches.len(), 2);
                state.toggle_whole_word();
                assert!(!state.can_present(1, false));
                state.refresh_matches(&terminal, 1, false);
                assert_eq!(
                    state.matches,
                    [SearchMatch {
                        line: 0,
                        col_start: 5,
                        col_end: 7
                    }]
                );
                if regex {
                    let memo = state.regex_memo_identity();
                    state.refresh_matches(&terminal, 1, true);
                    assert_eq!(memo, state.regex_memo_identity());
                } else {
                    state.set_query("i");
                    state.refresh_matches(&terminal, 1, false);
                    assert!(
                        state.matches.is_empty(),
                        "do not split an expanding lowercase mapping"
                    );
                    state.set_query("i\u{307}");
                    state.refresh_matches(&terminal, 1, false);
                    assert_eq!(
                        state.matches,
                        [SearchMatch {
                            line: 0,
                            col_start: 9,
                            col_end: 10
                        }]
                    );
                }
                state.toggle_whole_word();
            }
        }
    }

    #[test]
    fn whole_word_regex_retries_alternatives_and_preserves_draft_errors() {
        let mode = FindMode {
            use_regex: true,
            case_sensitive: true,
            whole_word: true,
        };
        for pattern in ["err|error", "(?x) err | error # comment"] {
            let (matches, error) = SearchEngine::search_with_mode(
                [SearchLine::Text("errors error")],
                pattern,
                mode,
                &mut None,
            );
            assert!(error.is_none(), "{error:?}");
            assert_eq!(
                matches,
                [SearchMatch {
                    line: 0,
                    col_start: 7,
                    col_end: 12
                }]
            );
        }
        assert!(SearchEngine::compile_regex("err)|(?:or", mode).is_err());
    }

    #[test]
    fn rejected_whole_word_candidates_do_not_exhaust_the_match_limit() {
        let text = format!("{} x", "x".repeat(MAX_SEARCH_MATCHES + 1));
        for use_regex in [false, true] {
            let (hits, warning) = SearchEngine::search_with_mode(
                [SearchLine::Text(&text)],
                "x",
                FindMode {
                    use_regex,
                    case_sensitive: true,
                    whole_word: true,
                },
                &mut None,
            );
            assert!(warning.is_none());
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].col_start, text.len() - 1);
        }
    }

    #[test]
    fn whole_word_history_restores_modes_and_keeps_legacy_entries_readable() {
        let legacy: SearchHistoryEntry = serde_json::from_str(
            r#"{"query":"foo","is_regex":false,"case_sensitive":false,"timestamp":"0"}"#,
        )
        .unwrap();
        assert!(!legacy.whole_word);
        let mut state = SearchState::new();
        state.history.push_front(legacy);
        state.set_query("foo");
        state.toggle_whole_word();
        state.close();
        assert_eq!(state.history.len(), 2);
        state.toggle_whole_word();
        state.set_query("draft");
        state.history_prev();
        assert!(state.whole_word);
        state.history_next();
        assert_eq!(state.query, "draft");
        assert!(!state.whole_word);
        state.history_prev();
        state.toggle_whole_word();
        assert!(state.history_nav_index.is_none());
    }

    #[test]
    fn live_and_decoded_rows_reuse_scratch_and_trim_before_allocating() {
        let mut cells = vec![TerminalCell::default(); 16_384];
        cells[0].character = 'İ';
        let mut scratch = SearchScratch::default();
        let live = SearchLine::Cells(Cow::Borrowed(&cells));
        let row = scratch.row(&live, true);
        assert_eq!(row.text, "i\u{307}");
        assert_eq!(row.columns, [(0, 1), (0, 1)]);
        assert!(scratch.columns.capacity() < cells.len());
        let allocations = (scratch.text.as_ptr(), scratch.columns.as_ptr());
        let decoded = SearchLine::Cells(Cow::Owned(cells));
        let row = scratch.row(&decoded, false);
        assert_eq!(row.text, "İ");
        assert_eq!(row.columns, [(0, 1)]);
        assert_eq!(
            (scratch.text.as_ptr(), scratch.columns.as_ptr()),
            allocations
        );
    }

    #[test]
    fn parsed_sigma_queries_match_themselves_in_live_and_history_rows() {
        for (prefix, styled) in [("", false), ("", true), ("界 ", false)] {
            let mut terminal = crate::terminal::TerminalState::new(32, 4);
            if styled {
                terminal.process_input(b"\x1b[31m");
            }
            terminal.process_input(format!("{prefix}ΟΣ").as_bytes());
            let start = if prefix.is_empty() { 0 } else { 3 };
            let expected = vec![SearchMatch {
                line: 0,
                col_start: start,
                col_end: start + 2,
            }];
            for history in [false, true] {
                if history {
                    terminal.process_input(b"\r\n\r\n\r\n\r\n");
                    let first = terminal.search_lines().next().unwrap();
                    if !styled && prefix.is_empty() {
                        assert!(matches!(first, SearchLine::Text(_)));
                    } else {
                        assert!(matches!(first, SearchLine::Scrollback(_)));
                    }
                }
                for case_sensitive in [true, false] {
                    let (hits, error) = SearchEngine::search_lines(
                        terminal.search_lines(),
                        "ΟΣ",
                        false,
                        case_sensitive,
                        &mut None,
                    );
                    assert!(error.is_none());
                    assert_eq!(hits, expected, "history={history} styled={styled} prefix={prefix:?} case_sensitive={case_sensitive}");
                }
            }
        }
    }

    #[test]
    fn parsed_scalar_query_folding_preserves_i_expansion_and_regex_sigma() {
        let mut terminal = crate::terminal::TerminalState::new(32, 4);
        terminal.process_input("界 İ ΟΣ ος".as_bytes());
        for history in [false, true] {
            if history {
                terminal.process_input(b"\r\n\r\n\r\n\r\n");
            }
            for query in ["İ", "i\u{307}"] {
                let (hits, error) = SearchEngine::search_lines(
                    terminal.search_lines(),
                    query,
                    false,
                    false,
                    &mut None,
                );
                assert!(error.is_none());
                assert_eq!(
                    hits,
                    vec![SearchMatch {
                        line: 0,
                        col_start: 3,
                        col_end: 4
                    }]
                );
            }
            let (hits, error) =
                SearchEngine::search_lines(terminal.search_lines(), "ΟΣ", true, false, &mut None);
            assert!(error.is_none());
            assert_eq!(
                hits,
                vec![
                    SearchMatch {
                        line: 0,
                        col_start: 5,
                        col_end: 7
                    },
                    SearchMatch {
                        line: 0,
                        col_start: 8,
                        col_end: 10
                    },
                ]
            );
        }
    }

    #[test]
    fn alternate_find_scans_only_live_rows_and_restores_primary_history_on_exit() {
        for regex in [false, true] {
            let mut terminal = TerminalState::new(24, 4);
            terminal.process_batch("甲界\r\n\r\n\r\n\r\n".as_bytes());
            let mut state = SearchState::new();
            state.set_query("界");
            state.use_regex = regex;
            state.refresh_matches(&terminal, 1, false);
            assert_eq!(state.current_match().unwrap().line, 0);
            terminal.process_batch(b"\x1b[?1049h\x1b[H");
            assert!(terminal.is_alt_buffer_active());
            let base = terminal.scrollback_len();
            assert!(base > 0);
            state.refresh_matches(&terminal, 1, true);
            assert!(state.matches.is_empty());
            let coverage = state.coverage.as_ref().unwrap();
            assert_eq!((coverage.start, coverage.end), (base, base + 4));
            assert_eq!((coverage.rows_visited, coverage.total_rows), (4, 4));
            assert!(!coverage.partial());
            assert_eq!(state.feedback(false, false).status, "No matches");
            let limited = terminal.retained_find_window(2, usize::MAX);
            assert_eq!((limited.rows(), limited.total_rows), (2, 4));
            assert!(limited.partial());
            terminal.process_batch("乙界\r\n丙界".as_bytes());
            let mut dirty = true;
            state.navigate(&terminal, &mut dirty, 1, FindMove::Previous);
            assert_eq!(state.matches.len(), 2);
            let hit = state.current_match().unwrap();
            assert_eq!((hit.line, hit.col_start, hit.col_end), (base + 1, 2, 4));
            terminal.process_batch(b"\x1b[?1049l");
            assert!(!terminal.is_alt_buffer_active());
            state.refresh_matches(&terminal, 1, true);
            assert_eq!(state.current_match().unwrap().line, 0);
        }
    }

    #[test]
    fn capped_retained_search_keeps_live_hits_in_terminal_order() {
        let mut terminal = TerminalState::new(86, 8);
        terminal.set_max_scrollback(3000);
        let mut output =
            b"needle needle needle needle needle needle needle needle needle\r\n".repeat(2800);
        output.extend_from_slice(b"needle tail needle");
        terminal.process_input(&output);

        for (use_regex, case_sensitive) in [(false, false), (false, true), (true, true)] {
            let mut state = SearchState::new();
            state.set_query(if use_regex { "n[e]edle" } else { "needle" });
            state.use_regex = use_regex;
            state.case_sensitive = case_sensitive;
            state.refresh_matches(&terminal, 1, false);
            assert_eq!(state.matches.len(), MAX_SEARCH_MATCHES);
            assert_eq!(state.error_message.as_deref(), Some(MATCH_LIMIT_MESSAGE));
            let coverage = state.coverage.as_ref().unwrap();
            assert!(coverage.rows_visited < coverage.rows());
            let admitted = terminal.retained_find_window(coverage.rows_visited, usize::MAX);
            assert_eq!(coverage.source_bytes_upper, admitted.source_bytes_upper);
            let feedback = state.feedback(false, false);
            assert!(feedback.can_navigate && feedback.error.is_none());
            assert_eq!(
                feedback.status,
                format!(
                    "1/20000 (limit) · 2223 rows · Partial: latest {} of {} rows",
                    coverage.rows_visited, coverage.total_rows
                )
            );
            assert!(state.matches[0].line > 0);
            assert!(state.matches.windows(2).all(|pair| {
                (pair[0].line, pair[0].col_start) < (pair[1].line, pair[1].col_start)
            }));
            assert_eq!(
                &state.matches[MAX_SEARCH_MATCHES - 2..],
                &[
                    SearchMatch {
                        line: 2800,
                        col_start: 0,
                        col_end: 6
                    },
                    SearchMatch {
                        line: 2800,
                        col_start: 12,
                        col_end: 18
                    },
                ],
            );
            state.preview_without_navigation();
            let mut dirty = false;
            state.navigate(&terminal, &mut dirty, 1, FindMove::Previous);
            assert_eq!(state.current_match().as_ref(), state.matches.last());
            state.navigate(&terminal, &mut dirty, 1, FindMove::Next);
            assert_eq!(state.current_match().as_ref(), state.matches.first());
        }
    }

    #[test]
    fn row_jumps_wrap_at_distinct_rows_and_edges_preserve_original_text() {
        use FindMove::*;
        let mut terminal = TerminalState::new(32, 6);
        terminal.process_input("中Foo foo\r\nskip\r\nFOO\r\nfoo Foo FOO".as_bytes());
        let mut state = SearchState::new();
        state.toggle();
        state.set_query("foo");
        let mut dirty = false;
        for (movement, index, text) in [
            (PreviousRow, 3, "foo"),
            (PreviousRow, 2, "FOO"),
            (NextRow, 3, "foo"),
            (Last, 5, "FOO"),
            (NextRow, 0, "Foo"),
            (Next, 1, "foo"),
            (NextRow, 2, "FOO"),
            (First, 0, "Foo"),
            (Previous, 5, "FOO"),
            (PreviousRow, 2, "FOO"),
            (PreviousRow, 0, "Foo"),
        ] {
            state.navigate(&terminal, &mut dirty, 7, movement);
            assert_eq!(state.matching_rows, 3);
            assert_eq!(state.current_match_index, index, "{movement:?}");
            assert_eq!(
                state
                    .copy_text(&terminal, 7, dirty, FindCopy::Match)
                    .unwrap(),
                text
            );
        }
        state.preview_without_navigation();
        state.navigate(&terminal, &mut dirty, 7, NextRow);
        assert_eq!(state.current_match_index, 0);
        state.preview_without_navigation();
        state.navigate(&terminal, &mut dirty, 7, PreviousRow);
        assert_eq!(state.current_match_index, 3);

        terminal.process_input(b"\r\nFOo");
        dirty = true;
        state.navigate(&terminal, &mut dirty, 7, NextRow);
        assert!(!dirty);
        assert_eq!(state.matching_rows, 4);
        assert_eq!(
            state
                .copy_text(&terminal, 7, dirty, FindCopy::Line)
                .unwrap(),
            "FOo"
        );
        assert!(!state.set_query("fo\no"));
        for movement in [First, Last, NextRow, PreviousRow] {
            state.navigate(&terminal, &mut dirty, 7, movement);
            assert_eq!(state.current_match_index, 6);
        }
        state.invalidate_results();
        assert_eq!(state.matching_rows, 0);
    }

    #[test]
    fn row_jump_never_changes_occurrence_within_the_only_matching_row() {
        let mut terminal = TerminalState::new(24, 3);
        terminal.process_input(b"foo foo FOO");
        let mut state = SearchState::new();
        state.set_query("foo");
        let mut dirty = false;
        state.navigate(&terminal, &mut dirty, 1, FindMove::Last);
        assert_eq!(state.feedback(false, false).status, "3/3 · 1 row");
        assert_eq!(state.feedback(true, false).status, "Updating…");
        for movement in [FindMove::NextRow, FindMove::PreviousRow] {
            state.navigate(&terminal, &mut dirty, 1, movement);
            assert_eq!(state.current_match_index, 2);
        }
        state.set_query("absent");
        state.navigate(&terminal, &mut dirty, 1, FindMove::PreviousRow);
        assert!(state.current_match().is_none());
        assert_eq!(state.matching_rows, 0);
    }

    #[test]
    fn highlights_and_navigation_require_the_current_query_and_pane() {
        let mut terminal = TerminalState::new(24, 4);
        terminal.process_input(b"one\r\ntwo\r\nTWO");
        let mut state = SearchState::new();
        state.toggle();
        state.set_query("one");
        state.refresh_matches(&terminal, 7, false);
        assert!(state.can_present(7, false));
        assert!(!state.can_present(8, false));
        assert!(!state.can_present(7, true));
        let feedback = state.feedback(true, false);
        assert_eq!(feedback.status, "Updating…");
        assert!(feedback.can_navigate && feedback.error.is_none());

        state.set_query("two");
        assert!(!state.can_present(7, false));
        let mut dirty = false;
        state.navigate(&terminal, &mut dirty, 7, FindMove::Previous);
        assert_eq!(state.current_match().unwrap().line, 2);
        assert!(state.can_present(7, false));
        state.toggle_case_sensitive();
        assert!(!state.can_present(7, false));
        state.navigate(&terminal, &mut dirty, 7, FindMove::Next);
        assert_eq!(state.current_match().unwrap().line, 1);
        assert_eq!(state.matches.len(), 1);
        state.close();
        assert!(!state.can_present(7, false));
    }

    #[test]
    fn pending_search_can_navigate_new_hits_but_preserves_invalid_pattern_feedback() {
        let mut terminal = TerminalState::new(24, 4);
        let mut search = SearchState::new();
        search.toggle();
        search.set_query("needle");
        search.refresh_matches(&terminal, 7, false);
        assert!(!search.feedback(false, false).can_navigate);
        terminal.process_input(b"needle");
        assert!(search.feedback(true, false).can_navigate);
        let mut dirty = true;
        search.navigate(&terminal, &mut dirty, 7, FindMove::Next);
        assert_eq!(search.feedback(dirty, false).status, "1/1");

        search.set_query("[");
        search.toggle_regex();
        search.refresh_matches(&terminal, 7, false);
        assert!(search.coverage.is_none());
        let invalid = search.feedback(true, false);
        assert!(invalid.error.is_some());
        assert!(!invalid.can_navigate);
        assert_eq!(invalid.status, search.feedback(false, false).status);
    }

    #[test]
    fn live_navigation_refreshes_deleted_match_before_the_debounce_tick() {
        for previous in [false, true] {
            let mut terminal = crate::terminal::TerminalState::new(24, 4);
            terminal.process_input(b"needle A\r\nneedle B\r\nneedle C");
            let mut state = SearchState::new();
            state.set_query("needle");
            state.refresh_matches(&terminal, 1, false);
            let old_matches = state.matches.clone();
            assert_eq!(old_matches.len(), 3);
            // The selected first match disappears while two matches survive.
            terminal.process_input(b"\x1b[1;1H\x1b[2Kgone");
            assert_eq!(state.matches.len(), 3, "no timer/frame refreshed yet");
            let mut dirty = true;
            state.navigate(&terminal, &mut dirty, 1, FindMove::step(previous));
            assert!(!dirty);
            assert_eq!(state.matches.len(), 2);
            assert_eq!(
                state.current_match(),
                Some(old_matches[if previous { 2 } else { 1 }]),
                "a missing cursor lands at the direction's edge without skipping it"
            );
            assert_eq!(state.query, "needle");
        }
    }

    #[test]
    fn live_navigation_preserves_surviving_match_and_rejects_other_session_coordinates() {
        for previous in [false, true] {
            let mut terminal = crate::terminal::TerminalState::new(24, 4);
            terminal.process_input(b"needle A\r\nneedle B");
            let mut state = SearchState::new();
            state.set_query("needle");
            state.refresh_matches(&terminal, 1, false);
            terminal.process_input(b"\r\nneedle C");
            let mut dirty = true;
            state.navigate(&terminal, &mut dirty, 1, FindMove::step(previous));
            assert!(!dirty);
            assert_eq!(state.matches.len(), 3);
            assert_eq!(
                state.current_match_index,
                if previous { 2 } else { 1 },
                "a surviving cursor moves exactly once"
            );

            let mut other = crate::terminal::TerminalState::new(24, 4);
            other.process_input(b"needle X\r\nneedle Y");
            // The other session deliberately reuses the same raw row/column IDs.
            let mut dirty = false;
            state.navigate(&other, &mut dirty, 2, FindMove::step(previous));
            assert_eq!(state.matches.len(), 2);
            assert_eq!(state.current_match_index, usize::from(previous));
        }
    }

    #[test]
    fn search_keeps_the_selected_hit_when_an_earlier_retained_row_is_evicted() {
        for refresh_before_navigation in [false, true] {
            let mut terminal = TerminalState::new(24, 4);
            terminal.set_max_scrollback(3);
            terminal.process_input(
                b"needle A\r\nneedle B\r\nneedle C\r\nfiller\r\nfiller\r\nfiller\r\n",
            );
            let mut state = SearchState::new();
            state.set_query("needle");
            state.refresh_matches(&terminal, 1, false);
            assert_eq!(state.matches.len(), 3);
            let mut dirty = false;
            state.navigate(&terminal, &mut dirty, 1, FindMove::Next);
            assert_eq!(state.current_match_index, 1);
            let bravo = terminal.raw_row_id_at_absolute(1).unwrap();
            let charlie = terminal.raw_row_id_at_absolute(2).unwrap();

            terminal.process_input(b"new filler\r\n");
            assert_eq!(terminal.raw_row_id_at_absolute(0), Some(bravo));
            assert_eq!(terminal.raw_row_id_at_absolute(1), Some(charlie));
            dirty = true;
            if refresh_before_navigation {
                assert!(state.refresh_matches(&terminal, 1, true));
                assert_eq!(state.matches.len(), 2);
                assert_eq!(state.current_match_index, 0, "the same hit is now first");
                dirty = false;
            }
            state.navigate(&terminal, &mut dirty, 1, FindMove::Next);
            assert!(!dirty);
            assert_eq!(state.matches.len(), 2);
            assert_eq!(
                terminal.raw_row_id_at_absolute(state.current_match().unwrap().line),
                Some(charlie)
            );
        }
    }

    #[test]
    fn navigation_enters_at_the_edge_after_a_live_refresh_evicts_the_current_hit() {
        for previous in [false, true] {
            let mut terminal = TerminalState::new(24, 4);
            terminal.set_max_scrollback(3);
            terminal.process_input(
                b"needle A\r\nneedle B\r\nneedle C\r\nfiller\r\nfiller\r\nfiller\r\n",
            );
            let mut state = SearchState::new();
            state.set_query("needle");
            state.refresh_matches(&terminal, 1, false);
            assert_eq!(state.matches.len(), 3);
            let survivors = [1, 2].map(|row| terminal.raw_row_id_at_absolute(row));

            terminal.process_input(b"new filler\r\n");
            assert!(!state.refresh_matches(&terminal, 1, true));
            assert_eq!(state.matches.len(), 2);
            let mut dirty = false;
            for expected in [usize::from(previous), usize::from(!previous)] {
                state.navigate(&terminal, &mut dirty, 1, FindMove::step(previous));
                let found = state.current_match().unwrap();
                assert_eq!(
                    terminal.raw_row_id_at_absolute(found.line),
                    survivors[expected]
                );
            }
        }
    }

    #[test]
    fn live_navigation_drops_erased_matches_and_refreshes_after_resize() {
        let mut terminal = crate::terminal::TerminalState::new(24, 4);
        terminal.process_input(b"needle");
        let mut state = SearchState::new();
        state.set_query("needle");
        state.refresh_matches(&terminal, 1, false);
        terminal.process_input(b"\r\x1b[2Kgone");
        let previous = false;
        let mut dirty = true;
        state.navigate(&terminal, &mut dirty, 1, FindMove::step(previous));
        assert!(!dirty);
        assert!(state.matches.is_empty());
        assert_eq!(state.current_match(), None);

        terminal.process_input(b"\r\x1b[2Kneedle");
        state.refresh_matches(&terminal, 1, false);
        terminal.on_resize(16, 6);
        let mut dirty = true;
        state.navigate(&terminal, &mut dirty, 1, FindMove::step(previous));
        assert!(!dirty);
        assert_eq!(state.matches.len(), 1);
        assert!(state.current_match().is_some());
    }

    use super::*;
    use crate::terminal::search_history_row;

    #[test]
    fn native_find_maps_original_clusters_to_live_and_retained_columns() {
        let mut terminal = TerminalState::new(64, 3);
        assert!(terminal
            .enable_native_grapheme_layout(crate::terminal::NativeGraphemeLayout::ReversibleWrap));
        // Plain and styled history can both have original text annotations.
        for byte in "e\u{301}X\r\nstandard\r\n\x1b[32m界👍🏽Y\x1b[0m".as_bytes() {
            terminal.process_input(&[*byte]);
        }
        let mut state = SearchState::new();
        for archived in [false, true] {
            if archived {
                terminal.process_input(b"\r\n\r\n\r\n");
                assert_eq!(terminal.scrollback_len(), 3);
            }
            for regex in [false, true] {
                state.use_regex = regex;
                for (query, line, col_start, col_end) in [
                    ("E\u{301}x", 0, 0, 2),
                    ("\u{301}", 0, 0, 1),
                    ("x", 0, 1, 2),
                    ("standard", 1, 0, 8),
                    ("界👍🏽", 2, 0, 4),
                    ("🏽", 2, 2, 4),
                    ("👍🏽y", 2, 2, 5),
                    ("Y", 2, 4, 5),
                ] {
                    state.set_query(query);
                    state.refresh_matches(&terminal, 1, false);
                    assert_eq!(
                        state.matches,
                        [SearchMatch {
                            line,
                            col_start,
                            col_end
                        }],
                        "query={query:?}, regex={regex}, archived={archived}"
                    );
                }
                // Omitting the combining mark must not join nonadjacent text.
                state.set_query("ex");
                state.refresh_matches(&terminal, 1, false);
                assert!(state.matches.is_empty());
            }
        }
    }

    #[test]
    fn native_find_navigates_each_physical_span_once_and_honors_word_boundaries() {
        let mut terminal = TerminalState::new(32, 2);
        assert!(terminal.enable_native_grapheme_model());
        terminal.process_input("e\u{301}👍🏽👩\u{200d}💻".as_bytes());
        let mut state = SearchState::new();
        state.use_regex = true;
        state.set_query(".");
        state.refresh_matches(&terminal, 1, false);
        assert_eq!(
            state.matches,
            [(0, 1), (1, 3), (3, 5)].map(|(col_start, col_end)| SearchMatch {
                line: 0,
                col_start,
                col_end
            })
        );
        let mut dirty = false;
        state.navigate(&terminal, &mut dirty, 1, FindMove::Next);
        assert_eq!(state.current_match().unwrap().col_start, 1);
        terminal.process_input(b"\r\n\r\n");
        assert!(state.refresh_matches(&terminal, 1, true));
        assert_eq!(state.current_match().unwrap().col_start, 1);
        state.navigate(&terminal, &mut dirty, 1, FindMove::Next);
        assert_eq!(state.current_match().unwrap().col_start, 3);
        state.whole_word = true;
        for regex in [false, true] {
            state.use_regex = regex;
            state.set_query("e");
            state.refresh_matches(&terminal, 1, false);
            assert!(state.matches.is_empty());
            state.set_query("e\u{301}");
            state.refresh_matches(&terminal, 1, false);
            assert_eq!(state.matches.len(), 1);
        }
        assert!(!state.set_query("👩\u{200d}💻"));
        assert!(state.error_message.is_some());
        assert_eq!(state.query, "e\u{301}");
    }

    #[test]
    fn native_find_keeps_clusters_after_dense_wide_history() {
        let mut terminal = TerminalState::new(256, 2);
        assert!(terminal.enable_native_grapheme_model());
        let prefix = "界".repeat(96);
        terminal.process_input(format!("{prefix}\r\n{prefix}e\u{301}\r\n\r\n").as_bytes());
        let mut state = SearchState::new();
        state.set_query("e\u{301}");
        state.refresh_matches(&terminal, 1, false);
        assert_eq!(
            state.matches,
            [SearchMatch {
                line: 1,
                col_start: 192,
                col_end: 193
            }]
        );
    }

    #[test]
    fn native_find_accounts_for_cluster_text_before_decoding_history() {
        let mut terminal = TerminalState::new(32, 2);
        assert!(terminal.enable_native_grapheme_model());
        terminal.process_input("e\u{301}\r\nok\r\n👍🏽\r\n".as_bytes());
        let recent = 2 * 32 * 4 + "👍🏽".len();
        let total = recent + "ok".len() + 32 * 4 + "e\u{301}".len();
        for (budget, rows, bytes) in [
            (recent - 1, 1, 32 * 4),
            (recent, 2, recent),
            (total - 1, 3, recent + "ok".len()),
            (total, 4, total),
        ] {
            let window = terminal.retained_find_window(4, budget);
            assert_eq!((window.rows(), window.source_bytes_upper), (rows, bytes));
            assert_eq!(window.partial(), rows != 4);
        }
    }

    #[test]
    fn history_navigation_restores_draft_and_modes() {
        let mut state = SearchState::new();
        state.set_query("older");
        state.close();
        state.set_query("newer");
        state.toggle_regex();
        state.close();
        state.set_query("unfinished");
        state.toggle_regex();
        state.toggle_case_sensitive();

        state.history_prev();
        assert_eq!(state.query, "newer");
        assert!(state.use_regex);
        assert!(!state.case_sensitive);
        state.history_prev();
        assert_eq!(state.query, "older");
        state.history_next();
        assert_eq!(state.query, "newer");
        state.history_next();
        assert_eq!(state.query, "unfinished");
        assert!(!state.use_regex);
        assert!(state.case_sensitive);
        assert!(state.history_nav_index.is_none());
        assert!(state.history_draft.is_none());
    }

    #[test]
    fn edited_history_becomes_the_new_draft() {
        let mut state = SearchState::new();
        state.set_query("saved");
        state.close();
        state.set_query("original draft");
        state.history_prev();
        state.push_query_text(" edit");
        state.history_prev();
        state.history_next();
        assert_eq!(state.query, "saved edit");
        state.history_prev();
        state.backspace();
        state.history_prev();
        state.history_next();
        assert_eq!(state.query, "save");
    }

    #[test]
    fn history_mode_edits_become_drafts_but_noop_input_preserves_navigation() {
        let mut state = SearchState::new();
        state.set_query("saved");
        state.close();
        state.set_query("draft");
        state.history_prev();
        assert!(!state.push_query_text("\n"));
        assert_eq!(state.history_nav_index, Some(0));
        state.history_next();
        assert_eq!(state.query, "draft");

        state.history_prev();
        state.toggle_regex();
        state.toggle_case_sensitive();
        assert!(state.history_nav_index.is_none());
        state.history_prev();
        assert!(!state.use_regex);
        assert!(!state.case_sensitive);
        state.history_next();
        assert_eq!(state.query, "saved");
        assert!(state.use_regex);
        assert!(state.case_sensitive);
    }

    #[test]
    fn history_remembers_mode_changes_and_resets_navigation_on_close() {
        let mut state = SearchState::new();
        state.set_query("same query");
        state.close();
        state.close();
        assert_eq!(state.history.len(), 1);
        state.toggle_regex();
        state.close();
        state.toggle_case_sensitive();
        state.close();
        assert_eq!(state.history.len(), 3);
        state.history_prev();
        state.history_prev();
        assert!(!state.case_sensitive);
        state.close();
        assert!(state.history_nav_index.is_none());
        state.history_prev();
        assert_eq!(state.history_nav_index, Some(0));
        assert!(state.use_regex);
        assert!(!state.case_sensitive);
    }

    // A deliberately simple prefix-counting oracle independent of the
    // optimized cursors. Exercise overlapping literals, UTF-8 gaps and fold
    // expansions in both borrowed scrollback and live-cell rows.
    #[test]
    fn plaintext_column_cursor_matches_reference() {
        for text in [
            "AAAAA",
            "aBaBa",
            "ééé-éaé",
            "İB İİİİİİB",
            "αβ ααβ",
            "",
            "--x--x",
        ] {
            let cells: Vec<_> = text
                .chars()
                .map(|character| TerminalCell {
                    character,
                    ..TerminalCell::default()
                })
                .collect();
            for query in [
                "A",
                "aa",
                "aba",
                "éé",
                "é",
                "i",
                "i\u{307}b",
                "i\u{307}i\u{307}",
                "αβ",
                "x",
                "missing",
            ] {
                for case_sensitive in [true, false] {
                    let (search_text, columns) = if case_sensitive {
                        (
                            text.to_string(),
                            text.chars().enumerate().map(|(i, _)| (i, i + 1)).collect(),
                        )
                    } else {
                        SearchEngine::fold_plain_text(text)
                    };
                    let query = if case_sensitive {
                        query.to_string()
                    } else {
                        query.to_lowercase()
                    };
                    let query_chars = query.chars().count();
                    let expected: Vec<_> = search_text
                        .char_indices()
                        .enumerate()
                        .filter(|(_, (byte, _))| search_text[*byte..].starts_with(&query))
                        .map(|(start, _)| SearchMatch {
                            line: 0,
                            col_start: columns[start].0,
                            col_end: columns[start + query_chars - 1].1,
                        })
                        .collect();
                    for line in [
                        SearchLine::Text(text),
                        SearchLine::Cells(Cow::Borrowed(&cells)),
                    ] {
                        let (actual, error) = SearchEngine::search_lines(
                            [line],
                            &query,
                            false,
                            case_sensitive,
                            &mut None,
                        );
                        assert!(error.is_none());
                        assert_eq!(
                            actual, expected,
                            "text={text:?}, query={query:?}, case={case_sensitive}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn regex_column_cursor_matches_reference_with_empty_matches_and_utf8_gaps() {
        for text in ["éAé B éAA", "αβ ααβ", "aaaa", "", "İB İİB"] {
            for pattern in ["A+", "a*", "^|A|$", "é|B", ".", "αβ", r"\b", "İB"] {
                for case_sensitive in [true, false] {
                    let regex = RegexBuilder::new(pattern)
                        .case_insensitive(!case_sensitive)
                        .build()
                        .unwrap();
                    let expected: Vec<_> = regex
                        .find_iter(text)
                        .filter(|mat| !mat.is_empty())
                        .map(|mat| SearchMatch {
                            line: 0,
                            col_start: text[..mat.start()].chars().count(),
                            col_end: text[..mat.end()].chars().count(),
                        })
                        .collect();
                    let (actual, error) = SearchEngine::search_lines(
                        [SearchLine::Text(text)],
                        pattern,
                        true,
                        case_sensitive,
                        &mut None,
                    );
                    assert!(error.is_none());
                    assert_eq!(actual, expected, "text={text:?}, pattern={pattern:?}");
                }
            }
        }
    }

    #[test]
    fn regex_cursor_maps_multiple_wide_cell_matches() {
        let mut cells = vec![TerminalCell::default(); 8];
        for start in [0, 4] {
            cells[start].character = '界';
            cells[start].flags.set_wide(true);
            cells[start + 1].flags.set_wide_continuation(true);
            cells[start + 2].character = 'é';
        }
        let (matches, error) = SearchEngine::search_lines(
            [SearchLine::Cells(Cow::Borrowed(&cells))],
            "界é",
            true,
            true,
            &mut None,
        );
        assert!(error.is_none());
        assert_eq!(
            matches,
            vec![
                SearchMatch {
                    line: 0,
                    col_start: 0,
                    col_end: 3
                },
                SearchMatch {
                    line: 0,
                    col_start: 4,
                    col_end: 7
                },
            ]
        );
    }

    #[test]
    fn regex_cache_keeps_failures_and_invalidates_on_pattern_or_mode_changes() {
        let mut cache = None;
        let (_, first_error) =
            SearchEngine::search_lines([SearchLine::Text("A")], "(", true, true, &mut cache);
        assert!(cache.as_ref().unwrap().compiled.is_err());
        let (_, repeated_error) =
            SearchEngine::search_lines([SearchLine::Text("A")], "(", true, true, &mut cache);
        assert_eq!(first_error, repeated_error);
        let (matches, error) =
            SearchEngine::search_lines([SearchLine::Text("A")], "a", true, true, &mut cache);
        assert!(matches.is_empty());
        assert!(error.is_none());
        assert!(cache.as_ref().unwrap().compiled.is_ok());
        let (matches, error) =
            SearchEngine::search_lines([SearchLine::Text("A")], "a", true, false, &mut cache);
        assert_eq!(matches.len(), 1);
        assert!(error.is_none());
        assert!(!cache.as_ref().unwrap().mode.case_sensitive);
        let (matches, error) =
            SearchEngine::search_lines([SearchLine::Text("A")], "[", true, false, &mut cache);
        assert!(matches.is_empty());
        assert!(error.is_some());
        assert!(cache.as_ref().unwrap().compiled.is_err());
    }

    #[test]
    fn dense_unicode_matches_keep_exact_columns_and_cap() {
        let text = "é".repeat(MAX_SEARCH_MATCHES + 1);
        for use_regex in [false, true] {
            let (matches, warning) = SearchEngine::search_lines(
                [SearchLine::Text(&text)],
                "é",
                use_regex,
                true,
                &mut None,
            );
            assert_eq!(matches.len(), MAX_SEARCH_MATCHES);
            assert_eq!(warning.as_deref(), Some(MATCH_LIMIT_MESSAGE));
            for (column, found) in matches.iter().enumerate() {
                assert_eq!(found.col_start, column);
                assert_eq!(found.col_end, column + 1);
            }
        }
    }

    #[test]
    fn test_search_state_toggle() {
        let mut state = SearchState::new();
        assert!(!state.is_open);
        state.toggle();
        assert!(state.is_open);
        state.toggle();
        assert!(!state.is_open);
    }

    #[test]
    fn test_match_navigation() {
        let mut state = SearchState::new();
        state.matches = vec![
            SearchMatch {
                line: 0,
                col_start: 0,
                col_end: 5,
            },
            SearchMatch {
                line: 1,
                col_start: 10,
                col_end: 15,
            },
        ];

        assert_eq!(state.current_match_index, 0);
        state.next_match();
        assert_eq!(state.current_match_index, 1);
        state.next_match();
        assert_eq!(state.current_match_index, 0); // 循环

        state.prev_match();
        assert_eq!(state.current_match_index, 1);
    }

    #[test]
    fn test_case_sensitive_toggle() {
        let mut state = SearchState::new();
        assert!(!state.case_sensitive);
        state.toggle_case_sensitive();
        assert!(state.case_sensitive);
    }

    #[test]
    fn test_regex_toggle() {
        let mut state = SearchState::new();
        assert!(!state.use_regex);
        state.toggle_regex();
        assert!(state.use_regex);
    }

    #[test]
    fn search_skips_wide_character_continuation_cells() {
        let mut row = vec![TerminalCell::default(); 6];
        row[0].character = '中';
        row[0].flags.set_wide(true);
        row[1].flags.set_wide_continuation(true);
        row[2].character = '文';
        row[2].flags.set_wide(true);
        row[3].flags.set_wide_continuation(true);
        let mut cache = None;

        let (matches, error) = SearchEngine::search(&[row], "中文", false, true, &mut cache);

        assert!(error.is_none());
        assert_eq!(
            matches,
            vec![SearchMatch {
                line: 0,
                col_start: 0,
                col_end: 4,
            }]
        );
    }

    #[test]
    fn case_fold_expansion_keeps_terminal_columns() {
        let mut row = vec![TerminalCell::default(); 3];
        row[0].character = 'İ';
        row[1].character = 'B';
        let mut cache = None;

        let (matches, _) = SearchEngine::search(&[row], "i\u{307}b", false, false, &mut cache);

        assert_eq!(matches[0].col_start, 0);
        assert_eq!(matches[0].col_end, 2);
    }

    #[test]
    fn structural_padding_is_not_searchable() {
        let row = vec![TerminalCell::default(); 1024];
        let mut cache = None;

        let (matches, _) = SearchEngine::search(&[row], " ", false, true, &mut cache);

        assert!(matches.is_empty());
    }

    #[test]
    fn match_count_is_bounded() {
        let cell = TerminalCell {
            character: 'A',
            ..TerminalCell::default()
        };
        let grid = vec![vec![cell; 1000]; 21];
        let mut cache = None;

        let (matches, warning) = SearchEngine::search(&grid, "A", false, true, &mut cache);

        assert_eq!(matches.len(), MAX_SEARCH_MATCHES);
        assert_eq!(warning.as_deref(), Some(MATCH_LIMIT_MESSAGE));
    }

    #[test]
    fn borrowed_plain_text_uses_identity_columns() {
        let lines = vec![SearchLine::Text("alpha beta alpha")];
        let mut cache = None;

        let (matches, error) = SearchEngine::search_lines(lines, "alpha", false, true, &mut cache);

        assert!(error.is_none());
        assert_eq!(
            matches,
            vec![
                SearchMatch {
                    line: 0,
                    col_start: 0,
                    col_end: 5,
                },
                SearchMatch {
                    line: 0,
                    col_start: 11,
                    col_end: 16,
                },
            ]
        );
    }

    #[test]
    fn borrowed_plain_text_case_fold_keeps_source_columns() {
        // `İ` folds to `i` + combining dot: the expansion still maps back to
        // its source cell, exactly like the per-cell fold.
        let lines = vec![SearchLine::Text("İB")];
        let mut cache = None;

        let (matches, _) = SearchEngine::search_lines(lines, "i\u{307}b", false, false, &mut cache);

        assert_eq!(matches[0].col_start, 0);
        assert_eq!(matches[0].col_end, 2);
    }

    #[test]
    fn mixed_borrowed_and_cell_rows_keep_line_indices_and_wide_spans() {
        let mut wide = vec![TerminalCell::default(); 4];
        wide[0].character = '中';
        wide[0].flags.set_wide(true);
        wide[1].flags.set_wide_continuation(true);
        wide[2].character = 'x';
        let lines = vec![
            SearchLine::Text("find me"),
            SearchLine::Cells(Cow::Borrowed(wide.as_slice())),
            SearchLine::Text("find again"),
        ];
        let mut cache = None;

        let (matches, _) = SearchEngine::search_lines(lines, "find", false, true, &mut cache);
        assert_eq!(
            matches,
            vec![
                SearchMatch {
                    line: 0,
                    col_start: 0,
                    col_end: 4,
                },
                SearchMatch {
                    line: 2,
                    col_start: 0,
                    col_end: 4,
                },
            ]
        );

        // A match starting on a wide character spans its continuation cell,
        // while the borrowed rows around it keep identity columns.
        let mut wide = vec![TerminalCell::default(); 4];
        wide[0].character = '中';
        wide[0].flags.set_wide(true);
        wide[1].flags.set_wide_continuation(true);
        wide[2].character = 'x';
        let lines = vec![
            SearchLine::Text("top"),
            SearchLine::Cells(Cow::Borrowed(wide.as_slice())),
        ];
        let (matches, _) = SearchEngine::search_lines(lines, "中x", false, true, &mut cache);
        assert_eq!(
            matches,
            vec![SearchMatch {
                line: 1,
                col_start: 0,
                col_end: 3,
            }]
        );
    }

    #[test]
    fn borrowed_text_match_count_is_bounded() {
        let line = "A".repeat(MAX_SEARCH_MATCHES + 1000);
        let lines = vec![SearchLine::Text(line.as_str())];
        let mut cache = None;

        let (matches, warning) = SearchEngine::search_lines(lines, "A", false, true, &mut cache);

        assert_eq!(matches.len(), MAX_SEARCH_MATCHES);
        assert_eq!(warning.as_deref(), Some(MATCH_LIMIT_MESSAGE));
    }

    #[test]
    fn regex_search_borrows_plain_text_with_identity_columns() {
        let lines = vec![
            SearchLine::Text("error: first"),
            SearchLine::Text("no problem"),
            SearchLine::Text("error: second"),
        ];
        let mut cache = None;

        let (matches, error) =
            SearchEngine::search_lines(lines, r"error: \w+", true, true, &mut cache);

        assert!(error.is_none());
        assert_eq!(
            matches,
            vec![
                SearchMatch {
                    line: 0,
                    col_start: 0,
                    col_end: 12,
                },
                SearchMatch {
                    line: 2,
                    col_start: 0,
                    col_end: 13,
                },
            ]
        );
    }

    #[test]
    fn invalid_regex_error_does_not_echo_controls() {
        let mut cache = None;
        let (matches, error) = SearchEngine::search_lines(
            vec![SearchLine::Text("text")],
            "(\u{1b}[31m\u{202e}",
            true,
            true,
            &mut cache,
        );
        assert!(matches.is_empty());
        let error = error.expect("unsafe query");
        assert!(error.contains("visual-spoofing"));
        assert!(!error.contains('\u{1b}'));
        assert!(!error.contains('\u{202e}'));
        let (matches, error) =
            SearchEngine::search_lines(vec![SearchLine::Text("text")], "(", true, true, &mut cache);
        assert!(matches.is_empty());
        let error = error.expect("compile failure");
        assert!(error.contains("Invalid regex"));
        assert_eq!(
            crate::review_text::find_error_summary(&error),
            "unclosed group"
        );
        assert!(!error.contains('\u{fffd}'));
        assert!(!error.contains('\u{1b}'));
        assert!(!error.contains('\u{202e}'));
        assert!(error.len() <= crate::review_text::MAX_REGEX_ERROR_BYTES);
        let mut state = SearchState::new();
        state.set_error_message(Some(format!(
            "Invalid regex: \u{1b}[31m{}",
            "x".repeat(400)
        )));
        let shown = state.error_message.expect("bounded error");
        assert!(!shown.contains('\u{1b}'));
        assert!(shown.len() <= crate::review_text::MAX_REGEX_ERROR_BYTES);
        assert!(shown.starts_with("Invalid regex"));
    }

    #[test]
    fn query_refuses_joined_or_truncated_copy_targets() {
        let mut state = SearchState::new();
        state.set_query("keep");
        state.current_match_index = 3;
        assert!(!state.push_query_text("er\nr\u{1b}or"));
        assert_eq!(state.query, "keep");
        assert_eq!(state.current_match_index, 3);
        assert!(!state.set_query(format!("{}x", "界".repeat(MAX_SEARCH_QUERY_BYTES))));
        assert_eq!(state.query, "keep");
        let filled = "x".repeat(MAX_SEARCH_QUERY_BYTES);
        assert!(state.set_query(&filled));
        assert!(!state.push_query_text("z"));
        assert_eq!(state.query, filled);
        assert!(state.backspace());
        assert!(!state.query_rejected());
        assert_eq!(state.query.len(), filled.len() - 1);

        state.history.push_front(SearchHistoryEntry {
            query: format!("{filled}!"),
            is_regex: false,
            case_sensitive: false,
            whole_word: false,
            timestamp: "0".into(),
        });
        state.history_prev();
        assert_eq!(state.query.len(), filled.len() - 1);
        assert!(state.history_nav_index.is_none());
        assert!(state.query_rejected());
        state.set_query("keep");
        state.set_query("err\u{202e}or");
        assert_eq!(state.query, "keep");
        assert!(!state.query.contains('\u{202e}'));
        assert!(!state.query.contains('\u{fffd}'));
        assert!(state
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains("not saved")));
        let mut row = vec![TerminalCell::default(); 8];
        for (index, character) in "error".chars().enumerate() {
            row[index].character = character;
        }
        let mut cache = None;
        let (matches, error) =
            SearchEngine::search(&[row], "err\u{fffd}or", false, true, &mut cache);
        assert!(matches.is_empty());
        assert!(error.is_some_and(|message| message.contains("visual-spoofing")));
    }

    #[test]
    fn history_restore_refuses_spoofed_queries() {
        let mut state = SearchState::new();
        state.set_query("keep");
        state.history.push_front(SearchHistoryEntry {
            query: "err\u{202e}or".into(),
            is_regex: false,
            case_sensitive: false,
            whole_word: false,
            timestamp: "0".into(),
        });
        state.history_prev();
        assert_eq!(state.query, "keep");
        assert!(state.history_nav_index.is_none());
        assert!(state
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains("not restored")));
    }
    #[test]
    fn streamed_scrollback_matches_decompressed_unicode_search() {
        use crate::terminal::ScrollbackLine;
        let mut seed = 0x05ee_df05_u64;
        let alphabet = [
            ' ', 'a', 'A', 'İ', 'Σ', 'ß', '中', '🦀', '\u{301}', 'i', 'x',
        ];
        let mut rows = Vec::new();
        for n in 0..512 {
            let mut row = Vec::new();
            for i in 0..(n % 97) {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let mut cell = TerminalCell {
                    character: alphabet[(seed as usize) % alphabet.len()],
                    foreground: if i % 3 == 0 {
                        Color::Rgb(1, 2, 3)
                    } else {
                        Color::Default
                    },
                    background: if i % 7 == 0 {
                        Color::Indexed(5)
                    } else {
                        Color::Default
                    },
                    hyperlink_id: crate::terminal::HyperlinkId::from_raw(if i % 2 == 0 {
                        7
                    } else {
                        0
                    }),
                    ..Default::default()
                };
                cell.flags.set_bold(i % 2 == 0);
                cell.flags.set_blink(i % 5 == 0);
                cell.flags
                    .set_wide(cell.character == '中' || cell.character == '🦀');
                row.push(cell);
                if cell.flags.wide() {
                    let mut continuation = TerminalCell::default();
                    continuation.flags.set_wide_continuation(true);
                    row.push(continuation);
                }
            }
            // Hyperlink/style-only spaces are retained by compression but
            // trimmed by search, unlike colored spaces and continuations.
            let mut trailing = TerminalCell {
                hyperlink_id: crate::terminal::HyperlinkId::from_raw(8),
                ..Default::default()
            };
            trailing.flags.set_bold(true);
            row.extend([trailing; 7]);
            row.extend([TerminalCell::default(); 13]);
            rows.push(ScrollbackLine::compress_frost_legacy(&row, n % 2 == 0));
        }
        let decoded: Vec<_> = rows.iter().map(ScrollbackLine::decompress).collect();
        for regex in [false, true] {
            for case in [false, true] {
                for query in [
                    "a", "A", " ", "  ", "İ", "i", "i\u{307}", "Σ", "σ", "ß", "中", "🦀",
                    "\u{301}", "aa", "x ", "[a中]+", ".", "^$", "absent",
                ] {
                    let expected = SearchEngine::search_lines(
                        decoded
                            .iter()
                            .map(|row| SearchLine::Cells(Cow::Borrowed(row))),
                        query,
                        regex,
                        case,
                        &mut None,
                    );
                    let actual = SearchEngine::search_lines(
                        rows.iter().map(search_history_row),
                        query,
                        regex,
                        case,
                        &mut None,
                    );
                    assert_eq!(
                        actual, expected,
                        "query={query:?}, regex={regex}, case={case}"
                    );
                }
            }
        }
    }

    #[test]
    fn plain_history_reuses_text_and_only_maps_lowercase_expansions() {
        let mut scratch = super::SearchScratch::default();
        scratch.fold_plain_text("Mixed text and some padding");
        let allocation = scratch.text.as_ptr();
        for text in ["ΣΟΣ", "abcK", "İ", "ÉİÆİ", "ASCII", ""] {
            scratch.fold_plain_text(text);
            let (folded, columns) = SearchEngine::fold_plain_text(text);
            assert_eq!(scratch.text, folded);
            assert_eq!(scratch.text.as_ptr(), allocation);
            if text.contains('İ') {
                assert_eq!(scratch.columns, columns);
            } else {
                assert!(scratch.columns.is_empty());
            }
        }
        scratch.fold_plain_text(&"İ".repeat(super::SearchScratch::MAX_TEXT_CAPACITY));
        scratch.release_oversized();
        assert_eq!(
            (scratch.text.capacity(), scratch.columns.capacity()),
            (0, 0)
        );
    }

    #[test]
    fn streamed_scratch_is_released_before_plain_or_live_row_is_requested() {
        use crate::terminal::ScrollbackLine;
        // Always disable the hook on exit, including assertion unwinding.
        struct ObservationGuard;
        impl Drop for ObservationGuard {
            fn drop(&mut self) {
                super::OBSERVED_SEARCH_SCRATCH.with(|observed| observed.set(None));
            }
        }
        let _guard = ObservationGuard;
        let live = [TerminalCell::default(); 10];
        let cell = TerminalCell {
            character: 'İ',
            foreground: Color::Red,
            ..Default::default()
        };
        // The 4096-column row follows normal routing and expands its spans
        // during lowercase literal search. Explicit Scrollback input also
        // tests the regex loop's retention contract for an oversized row;
        // normal routing currently sends such wide rows to the bulk fallback.
        for (use_regex, case_sensitive, cols, normal_routing) in [
            (false, false, 4096, true),
            (false, true, 65535, false),
            (true, false, 65535, false),
            (true, true, 65535, false),
        ] {
            let row = ScrollbackLine::compress_frost_legacy(&vec![cell; cols], false);
            let mut preflight = super::SearchScratch::default();
            preflight.scrollback(&row, !use_regex && !case_sensitive);
            assert!(preflight.columns.capacity() > super::SearchScratch::MAX_COLUMN_CAPACITY);
            drop(preflight);
            for live_first in [false, true] {
                super::OBSERVED_SEARCH_SCRATCH.with(|observed| observed.set(Some((0, 0))));
                let first = if normal_routing {
                    let line = crate::terminal::search_history_row(&row);
                    assert!(matches!(line, SearchLine::Scrollback(_)));
                    line
                } else {
                    SearchLine::Scrollback(&row)
                };
                let plain = SearchLine::Text("plain");
                let cells = SearchLine::Cells(Cow::Borrowed(&live));
                let tail = if live_first {
                    [cells, plain]
                } else {
                    [plain, cells]
                };
                let mut requested = 0;
                let rows = std::iter::once(first).chain(tail).inspect(|_| {
                    if requested > 0 {
                        let (text, columns) = super::OBSERVED_SEARCH_SCRATCH
                            .with(|observed| observed.get().unwrap());
                        assert!(
                            text <= super::SearchScratch::MAX_TEXT_CAPACITY
                                && columns <= super::SearchScratch::MAX_COLUMN_CAPACITY,
                            "oversized scratch before row {requested}: text={text}, columns={columns}, regex={use_regex}, case={case_sensitive}, live_first={live_first}"
                        );
                    }
                    requested += 1;
                });
                let (matches, error) = SearchEngine::search_lines(
                    rows,
                    "absent",
                    use_regex,
                    case_sensitive,
                    &mut None,
                );
                assert!(matches.is_empty());
                assert!(error.is_none());
                assert_eq!(requested, 3);
            }
        }
    }

    #[test]
    fn streamed_scrollback_scratch_releases_oversized_buffers() {
        use crate::terminal::ScrollbackLine;
        let mut scratch = super::SearchScratch::default();
        let cell = TerminalCell {
            character: 'İ',
            foreground: Color::Red,
            ..Default::default()
        };
        let longest =
            ScrollbackLine::compress_frost_legacy(&vec![cell; usize::from(u16::MAX)], false);
        scratch.scrollback(&longest, true);
        assert_eq!(scratch.columns.len(), 2 * usize::from(u16::MAX));
        assert_eq!(scratch.columns.last().copied(), Some((65534, 65535)));
        assert!(scratch.text.capacity() > super::SearchScratch::MAX_TEXT_CAPACITY);
        assert!(scratch.columns.capacity() > super::SearchScratch::MAX_COLUMN_CAPACITY);
        scratch.release_oversized();
        assert_eq!(scratch.text.capacity(), 0);
        assert_eq!(scratch.columns.capacity(), 0);
        let short = ScrollbackLine::compress_frost_legacy(&[cell], false);
        scratch.scrollback(&short, true);
        assert_eq!(scratch.text, "i\u{307}");
        assert_eq!(scratch.columns, [(0, 1), (0, 1)]);
        assert!(scratch.text.capacity() <= super::SearchScratch::MAX_TEXT_CAPACITY);
        assert!(scratch.columns.capacity() <= super::SearchScratch::MAX_COLUMN_CAPACITY);
        let (text_capacity, column_capacity) =
            (scratch.text.capacity(), scratch.columns.capacity());
        for _ in 0..100 {
            scratch.scrollback(&short, false);
            assert_eq!(scratch.text, "İ");
            assert_eq!(scratch.columns, [(0, 1)]);
            assert_eq!(
                (scratch.text.capacity(), scratch.columns.capacity()),
                (text_capacity, column_capacity)
            );
        }
    }

    #[test]
    fn streamed_scrollback_trims_style_links_but_preserves_color_and_wide_spaces() {
        use crate::terminal::ScrollbackLine;
        for kind in 0..5 {
            let mut cell = TerminalCell::default();
            match kind {
                0 => cell.flags.set_bold(true),
                1 => cell.hyperlink_id = crate::terminal::HyperlinkId::from_raw(7),
                2 => cell.foreground = Color::Blue,
                3 => cell.background = Color::Blue,
                _ => cell.flags.set_wide_continuation(true),
            }
            let cells = [
                TerminalCell {
                    character: 'x',
                    ..Default::default()
                },
                TerminalCell::default(),
                cell,
                TerminalCell::default(),
            ];
            let row = ScrollbackLine::compress_frost_legacy(&cells, false);
            for fold in [false, true] {
                let expected = SearchEngine::line_text_and_columns(&row.decompress(), fold);
                let mut scratch = super::SearchScratch::default();
                scratch.scrollback(&row, fold);
                assert_eq!((scratch.text, scratch.columns), expected, "kind={kind}");
            }
        }
    }

    #[test]
    fn streamed_scrollback_rle_cap_and_row_replacement_parity() {
        use crate::terminal::ScrollbackLine;
        let cell = TerminalCell {
            character: 'a',
            foreground: Color::Red,
            hyperlink_id: crate::terminal::HyperlinkId::from_raw(9),
            ..Default::default()
        };
        let long = ScrollbackLine::compress_frost_legacy(&vec![cell; 600], true);
        let rows = vec![long; 40];
        let expected: Vec<_> = rows.iter().map(ScrollbackLine::decompress).collect();
        for regex in [false, true] {
            let actual = SearchEngine::search_lines(
                rows.iter().map(search_history_row),
                "a",
                regex,
                true,
                &mut None,
            );
            let oracle = SearchEngine::search_lines(
                expected
                    .iter()
                    .map(|row| SearchLine::Cells(Cow::Borrowed(row))),
                "a",
                regex,
                true,
                &mut None,
            );
            assert_eq!(actual, oracle);
            assert_eq!(actual.0.len(), 20_000);
            assert_eq!(
                actual.0.last().map(|m| (m.line, m.col_start, m.col_end)),
                Some((33, 199, 200))
            );
            assert!(actual.1.is_some());
        }
        // No retained text/index can outlive replacement or reordering.
        let changed = ScrollbackLine::compress_frost_legacy(
            &[TerminalCell {
                character: 'z',
                ..cell
            }],
            false,
        );
        let rows = [changed.clone(), rows[0].clone(), changed];
        let actual = SearchEngine::search_lines(
            rows.iter().map(search_history_row),
            "z",
            false,
            true,
            &mut None,
        );
        assert_eq!(
            actual
                .0
                .iter()
                .map(|m| (m.line, m.col_start, m.col_end))
                .collect::<Vec<_>>(),
            [(0, 0, 1), (2, 0, 1)]
        );
    }

    #[test]
    fn streamed_scrollback_mixed_plain_live_and_oversized_rows_match() {
        use crate::terminal::ScrollbackLine;
        let cell = TerminalCell {
            character: 'İ',
            foreground: Color::Red,
            ..Default::default()
        };
        let long = ScrollbackLine::compress_frost_legacy(&vec![cell; usize::from(u16::MAX)], false);
        let live = vec![
            TerminalCell {
                character: 'x',
                ..Default::default()
            };
            10
        ];
        for regex in [false, true] {
            for case in [false, true] {
                let actual = SearchEngine::search_lines(
                    std::iter::once(crate::terminal::search_history_row(&long)).chain(
                        (0..100).flat_map(|_| {
                            [
                                SearchLine::Text("a x"),
                                SearchLine::Cells(Cow::Borrowed(&live)),
                            ]
                        }),
                    ),
                    "x",
                    regex,
                    case,
                    &mut None,
                );
                let decoded = long.decompress();
                let expected = SearchEngine::search_lines(
                    std::iter::once(SearchLine::Cells(Cow::Borrowed(&decoded))).chain(
                        (0..100).flat_map(|_| {
                            [
                                SearchLine::Text("a x"),
                                SearchLine::Cells(Cow::Borrowed(&live)),
                            ]
                        }),
                    ),
                    "x",
                    regex,
                    case,
                    &mut None,
                );
                assert_eq!(actual, expected);
                assert_eq!(actual.0.len(), 1100);
            }
        }
    }

    #[test]
    fn streamed_scrollback_width_budget_preserves_bulk_fallback() {
        use crate::terminal::ScrollbackLine;
        let cell = TerminalCell {
            character: 'İ',
            foreground: Color::Red,
            ..Default::default()
        };
        for cols in [4095, 4096, 4097, 8192, 65535] {
            let row = ScrollbackLine::compress_frost_legacy(&vec![cell; cols], false);
            if cols <= 4096 {
                assert!(matches!(
                    crate::terminal::search_history_row(&row),
                    SearchLine::Scrollback(_)
                ));
            } else {
                assert!(matches!(
                    crate::terminal::search_history_row(&row),
                    SearchLine::Cells(_)
                ));
            }
            for regex in [false, true] {
                for case in [false, true] {
                    let decoded = row.decompress();
                    let expected = SearchEngine::search_lines(
                        [SearchLine::Cells(Cow::Borrowed(&decoded))],
                        "i",
                        regex,
                        case,
                        &mut None,
                    );
                    let actual = SearchEngine::search_lines(
                        [crate::terminal::search_history_row(&row)],
                        "i",
                        regex,
                        case,
                        &mut None,
                    );
                    assert_eq!(actual, expected, "cols={cols}, regex={regex}, case={case}");
                }
            }
        }
    }
}
