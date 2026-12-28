//! 历史命令选择器：跨重启持久化命令的模糊搜索浮层（Ctrl+Shift+H 打开）。
//!
//! 记录与检索都建立在家族共享的 `jterm_core::command_history` JSONL 索引上
//! （与 anvil/forge 同名配置键、同文件格式），因此几个兄弟终端可以指向同
//! 一份历史文件。Enter 只把选中的命令回填到打开选择器的 pane，从不执行。
use crate::block_numbers::DAY_MS;
use crate::review_text::{bound_input_line, contains_spoofing_or_replacement};
use fuzzy_matcher::skim::SkimMatcherV2;
use fuzzy_matcher::FuzzyMatcher;
use jterm_core::command_history::CommandHistoryRecord;
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{hash_map::Entry, HashMap};
use std::sync::{Arc, Weak};

// Await admission without consuming a blocking-pool thread. Keep this permit
// inside the actual reader so even cancellation of its async task cannot admit
// a second disk read before the first finishes.
static HISTORY_LOAD_GATE: once_cell::sync::Lazy<Arc<iced::futures::lock::Mutex<()>>> =
    once_cell::sync::Lazy::new(|| Arc::new(iced::futures::lock::Mutex::new(())));

pub(crate) async fn load_snapshot_async(
    path: std::path::PathBuf,
    request: Weak<()>,
) -> HistorySnapshot {
    if request.strong_count() == 0 {
        return HistorySnapshot::default();
    }
    let permit = Arc::clone(&HISTORY_LOAD_GATE).lock_owned().await;
    if request.strong_count() == 0 {
        return HistorySnapshot::default();
    }
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if request.strong_count() == 0 {
            return HistorySnapshot::default();
        }
        HistoryPickerState::load_snapshot(&path)
    })
    .await
    .unwrap_or_default()
}

/// 打开选择器时加载的最大条数。与 forge 的历史面板一致：交互检索只需要
/// 一个近期工作集，读取同样限制在有界的文件尾部。
pub const PICKER_MAX_ENTRIES: usize = 2_000;
const PICKER_TAIL_BYTES: u64 = 4 * 1024 * 1024;
const MAX_HISTORY_RECORD_BYTES: usize = 1024 * 1024;

/// Dynamic-programming fuzzy scoring costs command length times query length,
/// even though Skim compresses its score matrix to two rows. Bound work, not
/// just the input byte limits: a valid pasted query against long history rows
/// otherwise blocks the UI thread for seconds. Above this budget Skim's linear
/// subsequence scorer still searches the complete command and cwd; only ranking
/// changes. UTF-8 byte lengths conservatively bound the character work.
const MAX_HISTORY_FUZZY_WORK: usize = 64 * 1024;
// 2,000 individually affordable rows can still require 131 million cells.
// Limit the sum for a single edit as well as each individual match.
const MAX_HISTORY_QUERY_WORK: usize = 2 * 1024 * 1024;

/// Oversized rows always use the linear matcher and cost no DP cells.
fn fuzzy_dp_work(record: &CommandHistoryRecord, query: &str) -> Option<usize> {
    let len = record.command.len() + record.cwd.as_ref().map_or(0, |cwd| 1 + cwd.len());
    let cells = len.saturating_mul(query.len());
    (cells <= MAX_HISTORY_FUZZY_WORK).then_some(cells)
}

enum FuzzyPass {
    Direct,
    Prefilter,
    Refine,
}

/// Only construct widgets and click payloads for the current page.
pub const MAX_RESULTS: usize = 15;

// As in file previews, budget the compiled pattern, the DFA cache and the
// cumulative remaining lengths before each search (including zero-width hits).
const REGEX_SIZE_LIMIT: usize = 2 * 1024 * 1024;
const REGEX_SCAN_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Candidate {
    index: usize,
    runs: usize,
    score: i64,
    // First non-empty match in the original command, or 0..0 for fuzzy
    // and metadata-only results. Never repeat a search during rendering.
    matched: std::ops::Range<usize>,
}

impl Candidate {
    fn rank(&self, frequent: bool) -> (Reverse<usize>, Reverse<i64>, usize) {
        (
            Reverse(if frequent { self.runs } else { 0 }),
            Reverse(self.score),
            self.index,
        )
    }
}

/// The cwd budget the shared writer enforces (`MAX_CWD_BYTES` in
/// `jterm_core::command_history`, 16 KiB — it is private there, so the number
/// is mirrored rather than imported). Reading with a stricter bound than the
/// writer means dropping the cwd off records that are perfectly well-formed
/// in the family file, so this must not drift below core's value.
const MAX_HISTORY_CWD_BYTES: usize = 16 * 1024;

/// A command's budget in the family-shared history JSONL, taken from that
/// file's own writer: `jterm_core::command_history` accepts up to
/// `review_input::MAX_REVIEW_INPUT_BYTES`. Reading it with the smaller OSC 133
/// replay budget instead would drop every longer record a sibling terminal
/// wrote — the record is valid, the reader just refuses it, and the user sees
/// history entries missing with no explanation.
pub(crate) const MAX_SHARED_HISTORY_COMMAND_BYTES: usize =
    jterm_core::review_input::MAX_REVIEW_INPUT_BYTES;

/// One-line overlay query budget, shared with the workflow picker so a paste
/// cannot grow the iced field and the per-entry fuzzy match without bound.
pub(crate) const MAX_HISTORY_QUERY_BYTES: usize = jterm_core::workflows::MAX_PICKER_QUERY_BYTES;

/// 把一条 OSC 133 重建的命令行修剪并校验为可持久化文本。返回 `None` 表示
/// 不应写入历史：空白命令，或含换行/控制字符的重建文本（例如 heredoc 的
/// 多行命令）——家族的 review-only 历史格式拒绝控制字符，这类文本也无法
/// 安全地回填到提示符。
pub fn sanitized_command(command: &str) -> Option<&str> {
    let trimmed = command.trim_matches(' ');
    crate::review_text::validate_single_line(trimmed, MAX_SHARED_HISTORY_COMMAND_BYTES).ok()
}

pub fn sanitized_cwd(cwd: &str) -> Option<&str> {
    if cwd.len() > MAX_HISTORY_CWD_BYTES
        || cwd.contains('\u{fffd}')
        || cwd.chars().any(char::is_control)
        || jterm_core::review_input::contains_visual_spoofing(cwd)
    {
        None
    } else {
        Some(cwd)
    }
}

const MAX_DISPLAY_CHARS: usize = 120;

/// 行展示的单行截断（按字符计，避免超长命令把浮层撑成多行）。只影响显示；
/// 回填到提示符的始终是完整命令文本。
pub fn display_command(command: &str) -> String {
    if command.len() > MAX_SHARED_HISTORY_COMMAND_BYTES {
        return "(command omitted: exceeds review limit)".to_string();
    }
    crate::review_text::visible_bounded_chars(command, 4 * 1024, MAX_DISPLAY_CHARS)
}

pub(crate) struct CommandPreview {
    pub(crate) text: String,
    /// UTF-8 byte range in the preview, excluding any generated ellipses.
    pub(crate) matched: Option<std::ops::Range<usize>>,
}

/// Project the cached match onto one continuous, bounded source excerpt.
/// A real trailing ellipsis is content. Only clipping adds a synthetic one.
/// Never search the joined preview, where the seam can create a false match.
fn visible_literal(
    source: &str,
    shown: &str,
    start: usize,
    query: &str,
) -> Option<std::ops::Range<usize>> {
    let visible = if source == shown {
        shown
    } else {
        shown.strip_suffix('…')?
    };
    let end = (start + query.len()).min(visible.len());
    let part = visible.get(start..end)?;
    (!part.is_empty() && source.starts_with(visible) && query.starts_with(part))
        .then_some(start..end)
}

/// Keep the executable visible even for a literal match near the end of
/// a very long command. Limit both scans to a fixed number of characters.
fn literal_preview(command: &str, start: usize, query: &str) -> CommandPreview {
    const HEAD: usize = 28;
    const TAIL: usize = MAX_DISPLAY_CHARS - HEAD - 1;
    let prefix = || {
        let text = display_command(command);
        let matched = visible_literal(command, &text, start, query);
        CommandPreview { text, matched }
    };
    let prefix_end = command.char_indices().nth(MAX_DISPLAY_CHARS - 1);
    if prefix_end
        .is_none_or(|(end, ch)| end + ch.len_utf8() == command.len() || start + query.len() <= end)
    {
        return prefix();
    }
    let Some((head_end, _)) = command.char_indices().nth(HEAD) else {
        return prefix();
    };
    // Give the match priority over leading context, reserving a character
    // for the trailing ellipsis if more text follows.
    let context = (TAIL - 1)
        .saturating_sub(query.chars().take(TAIL).count())
        .min(12);
    let tail_start = command[..start]
        .char_indices()
        .rev()
        .take(context)
        .last()
        .map_or(start, |(index, _)| index);
    if tail_start <= head_end {
        return prefix();
    }
    let mut text = crate::review_text::visible_bounded_chars(&command[..head_end], 256, HEAD);
    text.push('…');
    let offset = text.len();
    text.push_str(&crate::review_text::visible_bounded_chars(
        &command[tail_start..],
        4096,
        TAIL,
    ));
    let matched = visible_literal(
        &command[tail_start..],
        &text[offset..],
        start - tail_start,
        query,
    )
    .map(|range| offset + range.start..offset + range.end);
    CommandPreview { text, matched }
}

/// Compact cwd chrome for picker rows. The index may store 16 KiB paths; the
/// overlay only needs a short, formatting-safe suffix.
pub fn display_cwd(cwd: &str) -> String {
    const MAX_DISPLAY_CHARS: usize = 80;
    if cwd.len() > MAX_HISTORY_CWD_BYTES {
        return "(cwd omitted: exceeds history limit)".to_string();
    }
    crate::review_text::visible_bounded_chars(cwd, 256, MAX_DISPLAY_CHARS)
}

/// Exit-status filter for the persisted command snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HistoryStatus {
    #[default]
    All,
    Success,
    Failed,
}

impl HistoryStatus {
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Success,
            Self::Success => Self::Failed,
            Self::Failed => Self::All,
        }
    }

    fn matches(self, exit_code: i32) -> bool {
        match self {
            Self::All => true,
            Self::Success => exit_code == 0,
            Self::Failed => exit_code != 0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum HistoryAction {
    PreviousPage,
    NextPage,
    ToggleDirectory,
    ToggleRecent,
    CycleStatus,
    SetStatus(HistoryStatus),
    ToggleUnique,
    ToggleFrequent,
    ToggleLiteral,
    ToggleRegex,
    ToggleHelp,
    Reset,
}

impl HistoryAction {
    /// The editor and the ordered key handler must agree on which Ctrl
    /// shortcuts toggle a filter and therefore cannot auto-repeat.
    pub(crate) fn ctrl_filter(letter: &str) -> Option<Self> {
        let [key] = letter.as_bytes() else {
            return None;
        };
        Some(match key.to_ascii_lowercase() {
            b'f' => Self::ToggleLiteral,
            b'e' => Self::ToggleRegex,
            b'd' => Self::ToggleDirectory,
            b'o' => Self::CycleStatus,
            b'u' => Self::ToggleUnique,
            b'r' => Self::ToggleFrequent,
            b't' => Self::ToggleRecent,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopyPart {
    Command,
    Directory,
    PageJson,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopyFeedback {
    Command,
    Directory,
    NoDirectory,
    PageJson,
    PageTooLarge,
}

/// A toolbar click belongs to this selection, even when a later query or
/// a navigation round trip ends on the same immutable history record.
#[derive(Clone)]
pub(crate) struct CopyRequest {
    part: CopyPart,
    selection: Arc<()>,
    record: Arc<CommandHistoryRecord>,
}

impl std::fmt::Debug for CopyRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CopyRequest")
            .field("part", &self.part)
            .finish_non_exhaustive()
    }
}

fn record_directory(record: &CommandHistoryRecord) -> Option<&str> {
    record.cwd.as_deref().filter(|cwd| !cwd.trim().is_empty())
}

fn sanitized_record(mut record: CommandHistoryRecord) -> Option<Arc<CommandHistoryRecord>> {
    let command = sanitized_command(&record.command)?;
    if command.len() != record.command.len() {
        record.command = command.to_owned();
    }
    // Use the same missing directory for matching, grouping and export.
    // Keep nonblank paths byte-for-byte, including trailing spaces.
    if record_directory(&record).and_then(sanitized_cwd).is_none() {
        record.cwd = None;
    }
    Some(Arc::new(record))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MatchMode {
    Fuzzy,
    Literal,
    Regex,
}

#[derive(PartialEq, Eq)]
enum QueryState {
    Text,
    Filtered,
    Invalid(String),
    /// Unsafe or overlong metadata was refused. Keep the previous text
    /// editable, but never offer its rows until the user edits or resets.
    Rejected,
}

/// 历史选择器状态。`entries` 最新在前，在打开浮层
/// 时加载一次；期间新完成的命令会在下一次打开时出现。
pub struct HistoryPickerState {
    loading: Option<Arc<()>>,
    /// Fixed before the asynchronous read starts. A row cannot cross the
    /// 24-hour boundary as the user pages, edits or toggles filters.
    opened_at_ms: Option<u64>,
    /// The session that opened the picker, never the later active pane.
    target_session_id: Option<usize>,
    query: String,
    /// Keep the editable query intact. Matching and literal previews share
    /// the suffix after any metadata prefixes or leading @ escape.
    text_start: usize,
    query_state: QueryState,
    pub(crate) filter_help: bool,
    /// Rank across all pages. Only the view translates this to a local row.
    selected: usize,
    copy_selection: Arc<()>,
    copy_feedback: Option<CopyFeedback>,
    pub(crate) copy_key_claimed: bool,
    entries: Vec<Arc<CommandHistoryRecord>>,
    matcher: SkimMatcherV2,
    linear_matcher: SkimMatcherV2,
    current_directory: Option<String>,
    directory_only: bool,
    recent: bool,
    status: HistoryStatus,
    // Preserve the user's grouping preference while frequency ordering
    // temporarily groups the results.
    unique: bool,
    frequent: bool,
    mode: MatchMode,
    /// Include hits beyond the first page to narrow subsequent queries.
    candidates: Vec<Candidate>,
    matching_runs: usize,
    tail_unranked: bool,
    older_not_loaded: bool,
    #[cfg(test)]
    rebuild_count: usize,
}

/// Sanitized immutable rows prepared by a worker, without copying command text
/// when Iced clones a completion message.
#[derive(Debug, Default)]
pub(crate) struct HistorySnapshot {
    entries: Vec<Arc<CommandHistoryRecord>>,
    older_not_loaded: bool,
}

/// Accept only a retained row from the currently open snapshot, then close
/// before dispatch. New/open/load always allocates fresh record Arcs. A click
/// retains its original row across ordinary text edits, but cannot bypass
/// invalid filters or a new metadata scope. The destination is the opening's
/// stable session, as for keyboard history recall.
pub(crate) fn accept_clicked_record(
    picker: &mut Option<HistoryPickerState>,
    record: &Arc<CommandHistoryRecord>,
) -> Option<(usize, String)> {
    let state = picker.as_ref()?;
    let target = state.target_session_id?;
    let retained = match state.query_state {
        QueryState::Invalid(_) | QueryState::Rejected => return None,
        QueryState::Filtered => state
            .candidates
            .iter()
            .any(|hit| Arc::ptr_eq(&state.entries[hit.index], record)),
        QueryState::Text => state
            .entries
            .iter()
            .any(|current| Arc::ptr_eq(current, record)),
    };
    if !retained {
        return None;
    }
    let command = record.command.clone();
    *picker = None;
    Some((target, command))
}

impl HistoryPickerState {
    pub fn new(entries: Vec<CommandHistoryRecord>) -> Self {
        let opened_at_ms = crate::block_query::opened_at_ms();
        let mut state = Self {
            loading: None,
            opened_at_ms,
            target_session_id: None,
            query: String::new(),
            text_start: 0,
            query_state: QueryState::Text,
            filter_help: false,
            selected: 0,
            copy_selection: Arc::new(()),
            copy_feedback: None,
            copy_key_claimed: false,
            entries: entries.into_iter().filter_map(sanitized_record).collect(),
            matcher: SkimMatcherV2::default(),
            // A nonempty match always exceeds one matrix element, selecting
            // Skim's linear fallback without truncating either input.
            linear_matcher: SkimMatcherV2::default().element_limit(1),
            current_directory: None,
            directory_only: false,
            recent: false,
            status: HistoryStatus::All,
            unique: false,
            frequent: false,
            mode: MatchMode::Fuzzy,
            candidates: Vec::new(),
            matching_runs: 0,
            tail_unranked: false,
            older_not_loaded: false,
            #[cfg(test)]
            rebuild_count: 0,
        };
        state.rebuild_results(false);
        state
    }

    pub(crate) fn begin_load(target_session_id: usize, cwd: Option<String>) -> (Self, Weak<()>) {
        let mut state = Self::new(Vec::new());
        state.target_session_id = Some(target_session_id);
        state.set_current_directory(cwd);
        let identity = Arc::new(());
        let request = Arc::downgrade(&identity);
        state.loading = Some(identity);
        (state, request)
    }

    /// Keep edits made while loading. Only this opening may consume its reply;
    /// a dismissed picker cannot populate a later opening or reopen itself.
    pub(crate) fn finish_load(&mut self, request: &Weak<()>, snapshot: &HistorySnapshot) -> bool {
        if !self
            .loading
            .as_ref()
            .is_some_and(|identity| Weak::ptr_eq(&Arc::downgrade(identity), request))
        {
            return false;
        }
        self.loading = None;
        self.entries.clone_from(&snapshot.entries);
        self.older_not_loaded = snapshot.older_not_loaded;
        self.rebuild_results(false);
        true
    }

    pub(crate) fn is_loading(&self) -> bool {
        self.loading.is_some()
    }

    /// 从持久化索引加载最近的一段。读取是有界的（文件尾部窗口 + 条数上限），
    /// 文件缺失或损坏时得到一个空的选择器而不是错误。
    pub(crate) fn load_snapshot(path: &std::path::Path) -> HistorySnapshot {
        // The core's read_recent deduplicates by command before returning.
        // This view needs individual executions to filter older failures and
        // distinguish identical commands run in different directories.
        let snapshot = crate::persistence::prepare_command_history_path(path, false)
            .and_then(|()| crate::persistence::read_jsonl_tail(path, PICKER_TAIL_BYTES));
        let Ok((tail, tail_truncated)) = snapshot else {
            return HistorySnapshot::default();
        };
        let mut records = Vec::new();
        for line in tail
            .rsplit(|&byte| byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            if line.len().saturating_add(1) > MAX_HISTORY_RECORD_BYTES {
                continue;
            }
            let Some(record) = serde_json::from_slice(line).ok().and_then(sanitized_record) else {
                continue;
            };
            records.push(record);
            if records.len() > PICKER_MAX_ENTRIES {
                break;
            }
        }
        let older_not_loaded = tail_truncated || records.len() > PICKER_MAX_ENTRIES;
        records.truncate(PICKER_MAX_ENTRIES);
        HistorySnapshot {
            entries: records,
            older_not_loaded,
        }
    }

    #[cfg(test)]
    fn load(path: &std::path::Path) -> Self {
        let mut state = Self::new(Vec::new());
        let snapshot = Self::load_snapshot(path);
        state.entries = snapshot.entries;
        state.older_not_loaded = snapshot.older_not_loaded;
        state.rebuild_results(false);
        state
    }

    pub fn page_range(&self) -> std::ops::Range<usize> {
        let start = self.selected - self.page_selection();
        start..(start + MAX_RESULTS).min(self.match_count())
    }

    pub fn page_selection(&self) -> usize {
        self.selected % MAX_RESULTS
    }

    #[cfg(test)]
    fn page_indices(&self) -> impl ExactSizeIterator<Item = usize> + '_ {
        self.candidates[self.page_range()]
            .iter()
            .map(|hit| hit.index)
    }

    #[cfg(test)]
    fn filtered(&self) -> Vec<&CommandHistoryRecord> {
        self.page_indices()
            .map(|i| self.entries[i].as_ref())
            .collect()
    }

    #[cfg(test)]
    pub fn page_records(&self) -> impl ExactSizeIterator<Item = &Arc<CommandHistoryRecord>> {
        self.page_rows().map(|(record, _, _)| record)
    }

    /// Queued clicks retain the original row across page and query changes.
    /// Only acceptance copies the raw command.
    pub(crate) fn page_rows(
        &self,
    ) -> impl ExactSizeIterator<Item = (&Arc<CommandHistoryRecord>, CommandPreview, usize)> {
        self.candidates[self.page_range()].iter().map(move |hit| {
            let record = &self.entries[hit.index];
            let preview = if !hit.matched.is_empty() {
                literal_preview(
                    &record.command,
                    hit.matched.start,
                    &record.command[hit.matched.clone()],
                )
            } else {
                CommandPreview {
                    text: display_command(&record.command),
                    matched: None,
                }
            };
            (record, preview, hit.runs)
        })
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub(crate) fn query_error(&self) -> Option<&str> {
        match &self.query_state {
            QueryState::Text | QueryState::Filtered => None,
            QueryState::Invalid(error) => Some(error),
            QueryState::Rejected => {
                Some("Filter too long or contains unsupported characters. Edit or reset the query.")
            }
        }
    }

    pub fn current_directory(&self) -> Option<&str> {
        self.current_directory.as_deref()
    }

    /// Snapshot the invoking pane's directory. Exact string equality avoids
    /// treating sibling directories, prefixes or absent cwd metadata as local.
    pub fn set_current_directory(&mut self, cwd: Option<String>) {
        let cwd = cwd
            .filter(|cwd| std::path::Path::new(cwd).is_absolute() && sanitized_cwd(cwd).is_some());
        if self.current_directory == cwd {
            return;
        }
        let was_directory_only = self.directory_only;
        self.current_directory = cwd;
        if self.current_directory.is_none() {
            self.directory_only = false;
        }
        if was_directory_only {
            self.rebuild_results(false);
        }
    }

    pub fn directory_only(&self) -> bool {
        self.directory_only
    }

    pub fn recent(&self) -> bool {
        self.recent
    }

    fn age_ms(&self, record: &CommandHistoryRecord) -> Option<u64> {
        crate::block_query::age_ms(self.opened_at_ms, record.end_time_ms)
    }

    pub fn age_label(&self, record: &CommandHistoryRecord) -> Option<String> {
        self.age_ms(record).map(crate::block_query::age_label)
    }

    pub fn status(&self) -> HistoryStatus {
        self.status
    }

    pub fn unique(&self) -> bool {
        self.unique || self.frequent
    }

    pub fn frequent(&self) -> bool {
        self.frequent
    }

    pub fn literal(&self) -> bool {
        self.mode == MatchMode::Literal
    }

    pub fn regex(&self) -> bool {
        self.mode == MatchMode::Regex
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    pub fn match_count(&self) -> usize {
        self.candidates.len()
    }

    /// Executions represented by the matched rows across all loaded pages.
    pub fn matching_runs(&self) -> usize {
        self.matching_runs
    }

    pub fn older_not_loaded(&self) -> bool {
        self.older_not_loaded
    }

    pub fn apply_action(&mut self, action: HistoryAction) {
        match action {
            HistoryAction::PreviousPage => {
                return self.select(self.selected.saturating_sub(MAX_RESULTS))
            }
            HistoryAction::NextPage => return self.select(self.selected + MAX_RESULTS),
            HistoryAction::ToggleDirectory => {
                if self.current_directory.is_none() {
                    return;
                }
                self.directory_only = !self.directory_only;
            }
            HistoryAction::ToggleRecent => self.recent = !self.recent,
            HistoryAction::CycleStatus => self.status = self.status.next(),
            HistoryAction::SetStatus(status) => {
                if self.status == status {
                    return;
                }
                self.status = status;
            }
            HistoryAction::ToggleUnique => {
                self.unique = !self.unique();
                self.frequent = false;
            }
            HistoryAction::ToggleFrequent => self.frequent = !self.frequent,
            HistoryAction::ToggleLiteral | HistoryAction::ToggleRegex => {
                let mode = if matches!(action, HistoryAction::ToggleLiteral) {
                    MatchMode::Literal
                } else {
                    MatchMode::Regex
                };
                self.mode = if self.mode == mode {
                    MatchMode::Fuzzy
                } else {
                    mode
                };
            }
            HistoryAction::ToggleHelp => {
                self.filter_help = !self.filter_help;
                return;
            }
            HistoryAction::Reset => {
                self.filter_help = false;
                self.mode = MatchMode::Fuzzy;
                self.directory_only = false;
                self.recent = false;
                self.status = HistoryStatus::All;
                self.unique = false;
                self.frequent = false;
                self.query.clear();
                self.query_state = QueryState::Text;
            }
        }
        self.rebuild_results(false);
    }

    fn clear_invalid_results(&mut self, state: QueryState) {
        self.query_state = state;
        self.invalidate_copy();
        self.selected = 0;
        self.tail_unranked = false;
        self.text_start = 0;
        self.candidates.clear();
        self.matching_runs = 0;
    }

    fn rebuild_results(&mut self, extending: bool) {
        if self.query_state == QueryState::Rejected {
            return;
        }
        #[cfg(test)]
        {
            self.rebuild_count += 1;
        }
        let query = match crate::block_query::parse_history(&self.query) {
            Ok(query) => query,
            Err(error) => {
                self.clear_invalid_results(QueryState::Invalid(error.into()));
                return;
            }
        };
        self.selected = 0;
        self.tail_unranked = false;
        let grouped = self.unique();
        // Appending a character can change a predicate (@exit:1 → @exit:10)
        // or turn ordinary text into a new predicate. Only reuse candidates
        // and literal offsets when the exact parsed prefix stays unchanged.
        let text_start = self.query.len() - query.text.len();
        // Appending a regex operator can broaden results (e.g. abc → abc|d).
        let extending = extending
            && !self.regex()
            && self.query_error().is_none()
            && self.text_start == text_start;
        self.text_start = text_start;
        let has_metadata = self.recent || query.has_filters();
        self.query_state = if has_metadata || self.regex() {
            QueryState::Filtered
        } else {
            QueryState::Text
        };
        if !extending {
            self.candidates.clear();
            let mut groups: HashMap<_, usize> = HashMap::new();
            let mut duplicates = Vec::new();
            for (index, record) in self.entries.iter().enumerate() {
                if !self.status.matches(record.exit_code)
                    || (self.directory_only
                        && record.cwd.as_deref() != self.current_directory.as_deref())
                {
                    continue;
                }
                if has_metadata {
                    let age = self.age_ms(record);
                    if (self.recent && age.is_none_or(|ms| ms >= DAY_MS))
                        || !query.matches_history(record.exit_code, record_directory(record), age)
                        || !query.matches_command(Some(&record.command))
                    {
                        continue;
                    }
                }
                // Identical command/cwd pairs always match the same text. Count
                // eligible executions once, before scoring and pagination.
                if grouped || query.filters_count() {
                    match groups.entry((record.command.as_str(), record.cwd.as_deref())) {
                        Entry::Occupied(slot) => {
                            let first = *slot.get();
                            self.candidates[first].runs += 1;
                            if grouped {
                                continue;
                            }
                            duplicates.push((self.candidates.len(), first));
                        }
                        Entry::Vacant(slot) => {
                            slot.insert(self.candidates.len());
                        }
                    }
                }
                self.candidates.push(Candidate {
                    index,
                    runs: 1,
                    score: 0,
                    matched: 0..0,
                });
            }
            if query.filters_count() {
                // Preserve each run in newest-first order in the ungrouped view.
                // Copy totals by index to avoid hashing long commands twice.
                for (index, first) in duplicates {
                    self.candidates[index].runs = self.candidates[first].runs;
                }
                self.candidates.retain(|hit| query.matches_count(hit.runs));
            }
        }
        let has_text = !query.text.is_empty();
        self.invalidate_copy();
        if has_text {
            if self.regex() {
                if let Err(error) = self.filter_regex() {
                    self.clear_invalid_results(QueryState::Invalid(error));
                    return;
                }
            } else {
                self.filter_by_query();
            }
        }
        self.matching_runs = if grouped {
            self.candidates.iter().map(|hit| hit.runs).sum()
        } else {
            self.candidates.len()
        };
        if !self.frequent && (!has_text || self.mode != MatchMode::Fuzzy) {
            return;
        }

        // A previous edit may have partitioned the candidates. Break score
        // and count ties by the original snapshot index (newest first).
        let visible = self.candidates.len().min(MAX_RESULTS);
        let rank = |hit: &Candidate| hit.rank(self.frequent);
        if self.candidates.len() > visible {
            self.candidates.select_nth_unstable_by_key(visible, rank);
            self.tail_unranked = true;
        }
        self.candidates[..visible].sort_unstable_by_key(rank);
    }

    fn filter_regex(&mut self) -> Result<(), String> {
        let pattern = regex::RegexBuilder::new(&self.query[self.text_start..])
            .size_limit(REGEX_SIZE_LIMIT)
            .dfa_size_limit(REGEX_SIZE_LIMIT)
            .build()
            .map_err(|error| {
                if matches!(error, regex::Error::CompiledTooBig(_)) {
                    return "Regex exceeds the 2 MiB compiler limit. Simplify the pattern."
                        .to_owned();
                }
                let detail = crate::review_text::safe_regex_error(error);
                let summary = crate::review_text::find_error_summary(&detail);
                if summary == "Invalid regex" {
                    "Invalid regex. Check the pattern or switch to Literal.".to_owned()
                } else {
                    format!("Invalid regex · {summary}")
                }
            })?;

        let mut budget = REGEX_SCAN_LIMIT;
        for hit in &mut self.candidates {
            let command = &self.entries[hit.index].command;
            let mut matches = pattern.find_iter(command);
            let mut remaining = command.len();
            while remaining != 0 {
                budget = budget.checked_sub(remaining).ok_or(
                    "Regex scan limit reached. Narrow with @tree or @age, or avoid empty matches.",
                )?;
                let Some(found) = matches.next() else {
                    break;
                };
                if !found.is_empty() {
                    hit.matched = found.range();
                    break;
                }
                remaining = command.len() - found.end();
            }
        }
        self.candidates.retain(|hit| !hit.matched.is_empty());
        Ok(())
    }

    fn filter_by_query(&mut self) {
        if self.literal() {
            // Match shell syntax as written. A path in the cwd metadata
            // must not make an unrelated command look like an exact hit.
            let query = &self.query[self.text_start..];
            self.candidates.retain_mut(|hit| {
                // An extension cannot start earlier than its prefix's
                // first occurrence. Other edits reset the cached offsets.
                let suffix = &self.entries[hit.index].command[hit.matched.start..];
                let Some(offset) = suffix.find(query) else {
                    return false;
                };
                let start = hit.matched.start + offset;
                hit.matched = start..start + query.len();
                true
            });
            return;
        }

        // Decide using the whole matching set, never the order of a previously
        // ranked page. A selective paste and typing it one key at a time must
        // get identical scores even if they start with different candidates.
        if self.fuzzy_scores_fit() {
            self.filter_fuzzy(FuzzyPass::Direct);
        } else {
            self.filter_fuzzy(FuzzyPass::Prefilter);
            if self.fuzzy_scores_fit() {
                self.filter_fuzzy(FuzzyPass::Refine);
            }
        }
    }

    fn fuzzy_scores_fit(&self) -> bool {
        let query = &self.query[self.text_start..];
        self.candidates
            .iter()
            .filter_map(|hit| fuzzy_dp_work(&self.entries[hit.index], query))
            .try_fold(MAX_HISTORY_QUERY_WORK, usize::checked_sub)
            .is_some()
    }

    fn filter_fuzzy(&mut self, pass: FuzzyPass) {
        // Reuse one join buffer per pass. Preserve the literal space between
        // command and cwd so a query can still match across the boundary.
        let mut joined = String::new();
        let query = &self.query[self.text_start..];
        self.candidates.retain_mut(|hit| {
            let record = &self.entries[hit.index];
            let matcher = match pass {
                FuzzyPass::Prefilter => &self.linear_matcher,
                _ if fuzzy_dp_work(record, query).is_some() => &self.matcher,
                FuzzyPass::Direct => &self.linear_matcher,
                // The prefilter already computed the final score of long
                // records. Avoid joining and scanning those paths twice.
                FuzzyPass::Refine => return true,
            };
            let haystack = if let Some(cwd) = &record.cwd {
                joined.clear();
                joined.reserve(record.command.len() + 1 + cwd.len());
                joined.push_str(&record.command);
                joined.push(' ');
                joined.push_str(cwd);
                joined.as_str()
            } else {
                record.command.as_str()
            };
            let Some(value) = matcher.fuzzy_match(haystack, query) else {
                return false;
            };
            hit.score = value;
            true
        });
    }

    fn select(&mut self, index: usize) {
        let selected = index.min(self.match_count().saturating_sub(1));
        if self.selected != selected {
            self.invalidate_copy();
            self.selected = selected;
        }
        // The first page was already partitioned above. Sort the remaining
        // indices once, on demand, without re-scoring or reading more history.
        if self.selected >= MAX_RESULTS && self.tail_unranked {
            self.candidates[MAX_RESULTS..].sort_unstable_by_key(|hit| hit.rank(self.frequent));
            self.tail_unranked = false;
        }
    }

    pub fn select_next(&mut self) {
        self.select((self.selected + 1) % self.match_count().max(1));
    }

    pub fn select_prev(&mut self) {
        self.select(
            self.selected
                .checked_sub(1)
                .unwrap_or_else(|| self.match_count().saturating_sub(1)),
        );
    }

    pub fn select_first(&mut self) {
        self.select(0);
    }

    pub fn select_last(&mut self) {
        self.select(self.match_count().saturating_sub(1));
    }

    fn selected_index(&self) -> Option<usize> {
        if self.is_loading() {
            return None;
        }
        self.candidates.get(self.selected).map(|hit| hit.index)
    }

    fn invalidate_copy(&mut self) {
        self.copy_selection = Arc::new(());
        self.copy_feedback = None;
    }

    pub(crate) fn copy_feedback(&self) -> Option<CopyFeedback> {
        self.copy_feedback
    }

    pub(crate) fn copy_identity(&self) -> Arc<()> {
        Arc::clone(&self.copy_selection)
    }

    pub(crate) fn target_session_id(&self) -> Option<usize> {
        self.target_session_id
    }

    pub(crate) fn selected_has_directory(&self) -> bool {
        self.selected_index().is_some_and(|index| {
            record_directory(&self.entries[index])
                .is_some_and(crate::block_query::history_age::copyable_directory)
        })
    }

    pub(crate) fn copy_request(&self, part: CopyPart) -> Option<CopyRequest> {
        let record = &self.entries[self.selected_index()?];
        Some(CopyRequest {
            part,
            selection: self.copy_identity(),
            record: Arc::clone(record),
        })
    }

    /// Serialize only on a confirmed copy. Page indices already reflect the
    /// active sort, grouping and filters, including any lazily ranked tail.
    fn page_json(&self) -> Option<String> {
        #[derive(serde::Serialize)]
        struct Row<'a> {
            command: &'a str,
            cwd: Option<&'a str>,
            exit_code: i32,
            end_time_ms: Option<u64>,
            runs: usize,
        }

        // Count escaped bytes and JSON syntax as well as the source text.
        // On overflow discard the entire buffer, never copy a partial array.
        #[derive(Default)]
        struct PageBuffer(Vec<u8>);

        impl std::io::Write for PageBuffer {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if bytes.len() > crate::block_hit_copy::MAX_COPY_BYTES - self.0.len() {
                    return Err(std::io::ErrorKind::FileTooLarge.into());
                }
                self.0.extend_from_slice(bytes);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let rows: Vec<_> = self.candidates[self.page_range()]
            .iter()
            .map(|hit| {
                let record = &self.entries[hit.index];
                Row {
                    command: &record.command,
                    cwd: record_directory(record),
                    exit_code: record.exit_code,
                    end_time_ms: record.end_time_ms,
                    // An @count predicate can show a group total on each
                    // individual run. Count each represented run only once.
                    runs: if self.unique() { hit.runs } else { 1 },
                }
            })
            .collect();
        let mut bytes = PageBuffer::default();
        serde_json::to_writer(&mut bytes, &rows).ok()?;
        String::from_utf8(bytes.0).ok()
    }

    pub(crate) fn copy_selected(&mut self, request: &CopyRequest) -> Option<Cow<'_, str>> {
        let record = &self.entries[self.selected_index()?];
        if !Arc::ptr_eq(&self.copy_selection, &request.selection)
            || !Arc::ptr_eq(record, &request.record)
        {
            return None;
        }
        // Snapshot records are sanitized on admission. Never copy the bounded
        // preview, the home-abbreviated display path or the invoking pane's cwd.
        let (text, feedback) = match request.part {
            CopyPart::Command => (
                Some(Cow::Borrowed(record.command.as_str())),
                CopyFeedback::Command,
            ),
            CopyPart::Directory => match record_directory(record)
                .filter(|cwd| crate::block_query::history_age::copyable_directory(cwd))
            {
                Some(cwd) => (Some(Cow::Borrowed(cwd)), CopyFeedback::Directory),
                None => (None, CopyFeedback::NoDirectory),
            },
            CopyPart::PageJson => match self.page_json() {
                Some(json) => (Some(Cow::Owned(json)), CopyFeedback::PageJson),
                None => (None, CopyFeedback::PageTooLarge),
            },
        };
        self.copy_feedback = Some(feedback);
        text
    }

    pub fn selected_command(&self) -> Option<String> {
        sanitized_command(&self.entries[self.selected_index()?].command).map(str::to_string)
    }

    pub(crate) fn selected_recall(&self) -> Option<(usize, String)> {
        Some((self.target_session_id?, self.selected_command()?))
    }

    /// A paste or IME replacement may replace the entire editor selection.
    /// Never recall the old selection after rejecting that replacement, even
    /// if the user pasted plain text without any metadata prefix.
    pub(crate) fn set_editor_query(&mut self, raw: String) {
        self.apply_query(raw, true);
    }

    /// Raw keyboard edits preserve the legacy single-line text budget.
    pub fn set_query(&mut self, query: impl Into<String>) {
        self.apply_query(query.into(), false);
    }

    fn apply_query(&mut self, mut raw: String, editor: bool) {
        if raw.len() <= MAX_HISTORY_QUERY_BYTES {
            crate::block_query::normalize_history_spaces(&mut raw);
        }
        let query = bound_input_line(&raw, MAX_HISTORY_QUERY_BYTES);
        // Removing a control or clipping a path could turn a pasted filter
        // into a different, valid directory or exit code. Keep ordinary
        // searches (including escaped prefixes) on their usual input path.
        let invisible = contains_spoofing_or_replacement(&query);
        if invisible || raw != query {
            // Leading whitespace can become a replacement character, and
            // QueryClipboard can mark a control inside a field name. Check
            // both forms for metadata. Never run the unmarked projection.
            let filtered = |input: &str| {
                let token = input.trim_start();
                (token.starts_with('@')
                    || token.starts_with("-@")
                    || token
                        .split_once([':', '：'])
                        .is_some_and(|(key, _)| crate::block_query::history_age::is_key(key)))
                    && (input.len() > MAX_HISTORY_QUERY_BYTES
                        || !matches!(crate::block_query::parse_history(input), Ok(q) if !q.has_filters()))
            };
            if editor
                || self.regex()
                || filtered(&query)
                || filtered(&raw)
                || (invisible && filtered(&query.replace('\u{fffd}', "")))
            {
                self.clear_invalid_results(QueryState::Rejected);
                return;
            }
            if invisible {
                return;
            }
        }
        let rejected = self.query_state == QueryState::Rejected;
        if rejected || self.query != query {
            // Only a text extension with unchanged predicates can safely
            // narrow the set. Check the parsed prefix in rebuild_results.
            let extending = !rejected && !self.query.is_empty() && query.starts_with(&self.query);
            if rejected {
                self.query_state = QueryState::Text;
            }
            self.query = query;
            self.rebuild_results(extending);
        }
    }

    /// Append typed text. Returns whether the stored query changed.
    pub fn push_query_text(&mut self, text: &str) -> bool {
        let previous = self.query.clone();
        let mut query = previous.clone();
        query.push_str(text);
        self.set_query(query);
        self.query != previous
    }

    /// Delete the last character of the query. Returns whether anything was
    /// deleted.
    pub fn backspace(&mut self) -> bool {
        if self.query.pop().is_none() && self.query_state != QueryState::Rejected {
            return false;
        }
        self.query_state = QueryState::Text;
        self.rebuild_results(false);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block_numbers::{HOUR_MS, MINUTE_MS};

    fn write_private(path: &std::path::Path, contents: impl AsRef<[u8]>) {
        std::fs::write(path, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    fn record(command: &str, cwd: Option<&str>, exit_code: i32) -> CommandHistoryRecord {
        CommandHistoryRecord {
            command: command.to_string(),
            cwd: cwd.map(str::to_string),
            exit_code,
            end_time_ms: None,
        }
    }

    fn session_picker(target: usize, entries: Vec<CommandHistoryRecord>) -> HistoryPickerState {
        let mut picker = HistoryPickerState::new(entries);
        picker.target_session_id = Some(target);
        picker
    }

    const OPENED: u64 = 1_800_000_000_000;

    fn ended(command: &str, end_time_ms: u64) -> CommandHistoryRecord {
        CommandHistoryRecord {
            end_time_ms: Some(end_time_ms),
            ..record(command, Some("/work"), 1)
        }
    }

    #[test]
    fn history_age_labels_use_whole_units_and_never_infer_a_missing_time() {
        let mut state = HistoryPickerState::new(Vec::new());
        state.opened_at_ms = Some(OPENED);
        for (age, label) in [
            (0, "now"),
            (999, "now"),
            (1_000, "1s"),
            (MINUTE_MS - 1, "59s"),
            (MINUTE_MS, "1m"),
            (HOUR_MS - 1, "59m"),
            (HOUR_MS, "1h"),
            (DAY_MS - 1, "23h"),
            (DAY_MS, "1d"),
            (7 * DAY_MS, "7d"),
        ] {
            assert_eq!(
                state.age_label(&ended("ls", OPENED - age)).as_deref(),
                Some(label)
            );
        }
        assert_eq!(state.age_label(&record("ls", None, 0)), None);
        assert_eq!(state.age_label(&ended("ls", OPENED + 1)), None);
        state.opened_at_ms = None;
        assert_eq!(state.age_label(&ended("ls", 0)), None);
    }

    #[test]
    fn asynchronous_history_uses_the_opening_instant_and_exact_day_boundary() {
        let (mut state, request) = HistoryPickerState::begin_load(7, Some("/work".into()));
        state.opened_at_ms = Some(OPENED);
        state.apply_action(HistoryAction::ToggleRecent);
        state.set_query("@距今：>=23小时　@tree:/work @exit:1");
        assert_eq!(state.query(), "@距今：>=23小时 @tree:/work @exit:1");
        let snapshot = HistorySnapshot {
            entries: vec![
                Arc::new(ended("future", OPENED + 1)),
                Arc::new(ended("now", OPENED)),
                Arc::new(ended("inside", OPENED - DAY_MS + 1)),
                Arc::new(ended("boundary", OPENED - DAY_MS)),
                Arc::new(ended("old", OPENED - 8 * DAY_MS)),
                Arc::new(record("undated", None, 1)),
            ],
            older_not_loaded: false,
        };
        assert!(state.finish_load(&request, &snapshot));
        assert_eq!(state.selected_recall(), Some((7, "inside".into())));
        assert_eq!(state.match_count(), 1);
        assert_eq!(state.age_label(state.filtered()[0]).as_deref(), Some("23h"));
        assert!(!state.finish_load(&request, &HistorySnapshot::default()));
        state.set_query("@age:1d..7d");
        assert_eq!(state.match_count(), 0);
        state.apply_action(HistoryAction::ToggleRecent);
        assert_eq!(state.selected_command().as_deref(), Some("boundary"));
        assert_eq!(state.match_count(), 1);
        state.set_query("@age:unknown");
        assert_eq!(state.page_indices().collect::<Vec<_>>(), [0, 5]);
        state.apply_action(HistoryAction::ToggleRecent);
        assert!(state.selected_recall().is_none());
        state.apply_action(HistoryAction::Reset);
        assert!(!state.recent());
        assert_eq!(state.match_count(), 6);
        state.set_query("@age:<24h");
        assert_eq!(state.page_indices().collect::<Vec<_>>(), [1, 2]);
        assert_eq!(state.opened_at_ms, Some(OPENED));
    }

    #[test]
    fn run_counts_preserve_repetitions_until_grouped_and_follow_status_and_directory() {
        let mut state = session_picker(
            4,
            vec![
                record("job", Some("/b"), 0),
                record("job", Some("/a"), 0),
                record("job-2", Some("/a"), 1),
                record("job", Some("/a"), 1),
                record("job", Some("/b"), 1),
                record("job", Some("/a"), 2),
            ],
        );
        state.set_current_directory(Some("/b".into()));
        state.set_query("@次数：2..3　job");
        assert_eq!(state.query(), "@次数：2..3 job");
        let rows = |picker: &HistoryPickerState| {
            picker
                .page_rows()
                .map(|(row, _, count)| (row.exit_code, count))
                .collect::<Vec<_>>()
        };
        assert_eq!(rows(&state), [(0, 2), (0, 3), (1, 3), (1, 2), (2, 3)]);
        assert_eq!(state.matching_runs(), 5);
        state.apply_action(HistoryAction::ToggleUnique);
        assert_eq!(rows(&state), [(0, 2), (0, 3)]);
        state.apply_action(HistoryAction::ToggleFrequent);
        assert_eq!(rows(&state), [(0, 3), (0, 2)]);
        assert_eq!(state.matching_runs(), 5);
        state.apply_action(HistoryAction::SetStatus(HistoryStatus::Failed));
        assert_eq!(rows(&state), [(1, 2)]);
        assert_eq!(state.matching_runs(), 2);
        state.apply_action(HistoryAction::ToggleUnique);
        assert_eq!(rows(&state), [(1, 2), (2, 2)]);
        state.apply_action(HistoryAction::ToggleDirectory);
        assert_eq!(state.matching_runs(), 0);
        state.set_query("@count:1");
        assert_eq!(rows(&state), [(1, 1)]);
    }

    #[test]
    fn count_uses_all_eligible_runs_before_paging_and_prefix_edits_restore_hits() {
        let mut rows = (0..=MAX_RESULTS)
            .map(|n| ended(&format!("job-{n}"), OPENED))
            .collect::<Vec<_>>();
        rows.extend(vec![ended("test", OPENED); 10]);
        rows.push(ended("test", OPENED - DAY_MS));
        rows.push(record("test", Some("/work"), 0));
        let mut state = session_picker(4, rows);
        state.opened_at_ms = Some(OPENED);
        state.set_query("@exit:1 @age:<1d @count:1");
        assert_eq!(state.match_count(), MAX_RESULTS + 1);
        state.select_last();
        let stale = Arc::clone(state.page_records().next().unwrap());
        assert!(state.push_query_text("0"));
        assert_eq!(state.match_count(), 10);
        assert_eq!(state.selected_recall(), Some((4, "test".into())));
        assert!(state.page_rows().all(|(_, _, count)| count == 10));
        let mut picker = Some(state);
        assert!(accept_clicked_record(&mut picker, &stale).is_none());
        let state = picker.as_mut().unwrap();
        state.set_query("@count:>=12");
        assert_eq!(state.match_count(), 12);
        state.apply_action(HistoryAction::ToggleRecent);
        assert_eq!(state.match_count(), 0);
        state.set_query("@count:0");
        assert!(state.query_error().is_none());
        assert!(state.selected_recall().is_none());
    }

    #[test]
    fn age_filters_precede_grouping_frequency_and_pagination() {
        let mut rows = vec![
            ended("job-0", OPENED - DAY_MS),
            ended("job-0", OPENED - 1),
            record("job-0", Some("/work"), 1),
        ];
        rows.extend((0..=MAX_RESULTS).map(|n| ended(&format!("job-{n}"), OPENED - MINUTE_MS)));
        let mut state = session_picker(4, rows);
        state.opened_at_ms = Some(OPENED);
        state.apply_action(HistoryAction::ToggleFrequent);
        state.apply_action(HistoryAction::ToggleRecent);
        state.set_query("@age:<24h job");
        assert_eq!(state.match_count(), MAX_RESULTS + 1);
        assert_eq!(state.matching_runs(), MAX_RESULTS + 2);
        let (top, _, runs) = state.page_rows().next().unwrap();
        assert_eq!(top.end_time_ms, Some(OPENED - 1));
        assert_eq!(runs, 2);
        state.apply_action(HistoryAction::NextPage);
        assert_eq!(state.page_range(), MAX_RESULTS..MAX_RESULTS + 1);
        assert_eq!(state.age_label(state.filtered()[0]).as_deref(), Some("1m"));
        state.set_query("@age:1m");
        assert_eq!(state.matching_runs(), MAX_RESULTS + 1);
        // An appended 's' changes the predicate and must restore excluded rows.
        assert!(state.push_query_text("s"));
        assert_eq!(state.matching_runs(), 1);
        assert_eq!(state.selected_recall(), Some((4, "job-0".into())));
        assert_eq!(state.filtered()[0].end_time_ms, Some(OPENED - 1));
    }

    #[test]
    fn leading_command_words_limit_counts_regex_and_recall() {
        let mut state = session_picker(
            4,
            vec![
                record("cargo test --lib", Some("/work"), 1),
                record("cargo test --lib", Some("/work"), 1),
                record("cargo test --doc", Some("/work"), 0),
                record("cargo test-next --lib", Some("/work"), 1),
                record("echo cargo test --lib", Some("/work"), 1),
                record("cargo-nextest run", Some("/work"), 0),
            ],
        );
        state.set_query("@cmd:cargo");
        assert_eq!(state.match_count(), 4);
        state.set_query("@cmd:cargo-nextest");
        assert_eq!(
            state.selected_command().as_deref(),
            Some("cargo-nextest run")
        );
        state.set_query("@命令：“cargo test”　@次数：>=2");
        assert_eq!(state.match_count(), 2);
        assert_eq!(
            state.selected_recall(),
            Some((4, "cargo test --lib".into()))
        );
        let old = state.copy_request(CopyPart::Command).unwrap();
        state.set_query("@cmd:\"cargo test");
        assert!(state.query_error().is_some());
        assert!(state.copy_selected(&old).is_none());
        assert!(state.selected_recall().is_none());
        state.apply_action(HistoryAction::ToggleRegex);
        state.set_query(r#"@cmd:"cargo test" --d.c$"#);
        assert_eq!(
            state.selected_command().as_deref(),
            Some("cargo test --doc")
        );
        state.set_query(r#"@cmd:"cargo test" --lib$"#);
        assert_eq!(state.match_count(), 2);
    }

    #[test]
    fn command_fragments_limit_groups_before_sort_and_invalidate_stale_copies() {
        let mut state = session_picker(
            8,
            vec![
                record("cargo test --doc", Some("/work"), 0),
                record("cargo test --lib", Some("/work"), 1),
                record("cargo test --lib --dry-run", Some("/work"), 0),
                record("cargo test --lib", Some("/work"), 1),
                record("cargo test --lib", Some("/else"), 0),
                record("echo ignore", Some("/test"), 0),
            ],
        );
        state.apply_action(HistoryAction::ToggleFrequent);
        state.set_query("@contains:test -@contains:--dry-run");
        assert_eq!(state.matching_runs(), 4);
        assert_eq!(state.page_indices().collect::<Vec<_>>(), [1, 0, 4]);
        state.set_editor_query("@包含：“test --”　-@contains:--dry-run @次数：>=2".into());
        let rows = copied_page(&mut state);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["command"], "cargo test --lib");
        assert_eq!(rows[0]["runs"], 2);
        let old = state.copy_request(CopyPart::PageJson).unwrap();
        state.set_query("@contains:test -@contains:--");
        assert_eq!(state.match_count(), 0);
        assert!(state.selected_recall().is_none());
        assert!(state.copy_selected(&old).is_none());
        assert!(state.push_query_text("lib"));
        assert_eq!(
            state.selected_recall(),
            Some((8, "cargo test --doc".into()))
        );
        state.apply_action(HistoryAction::ToggleRegex);
        state.set_query("@contains:--lib --lib$");
        assert_eq!(state.matching_runs(), 3);
        state.set_query("-@contains:\"test");
        assert!(state.query_error().is_some());
        assert!(state.copy_request(CopyPart::PageJson).is_none());
    }

    #[test]
    fn recent_and_invalid_age_edits_reject_queued_actions() {
        let mut state = session_picker(
            4,
            vec![ended("stale", OPENED - DAY_MS), ended("fresh", OPENED)],
        );
        state.opened_at_ms = Some(OPENED);
        let stale = Arc::clone(state.page_records().next().unwrap());
        let old_copy = state.copy_request(CopyPart::Command).unwrap();
        state.apply_action(HistoryAction::ToggleRecent);
        assert!(state.copy_selected(&old_copy).is_none());
        let mut picker = Some(state);
        assert!(accept_clicked_record(&mut picker, &stale).is_none());
        let state = picker.as_mut().unwrap();
        let fresh = Arc::clone(state.page_records().next().unwrap());
        let copy = state.copy_request(CopyPart::Command).unwrap();
        for bad in [
            "@age:",
            "@age:7d..1d",
            "@age:1h @距今:2小时",
            "@age:<2\n4h",
            "@age:<2\u{fffd}4h",
            &format!("@age:<24h{}", " ".repeat(MAX_HISTORY_QUERY_BYTES)),
        ] {
            let state = picker.as_mut().unwrap();
            state.set_editor_query(bad.to_owned());
            assert!(state.query_error().is_some(), "{bad:?}");
            state.apply_action(HistoryAction::ToggleRecent);
            assert!(state.selected_recall().is_none());
            assert!(state.copy_selected(&copy).is_none());
            assert!(accept_clicked_record(&mut picker, &fresh).is_none());
        }
        picker.as_mut().unwrap().set_query("@age:0ms");
        assert_eq!(
            accept_clicked_record(&mut picker, &fresh),
            Some((4, "fresh".into()))
        );
    }

    #[test]
    fn excluded_runs_precede_count_filters_grouping_and_page_copy() {
        let mut picker = session_picker(
            4,
            vec![
                record("build", Some("/work"), 1),
                record("build", Some("/work"), 0),
                record("build", Some("/work"), 2),
                record("test", Some("/work"), 1),
                record("test", Some("/work"), 0),
                record("build", Some("/work/vendor"), 1),
                record("build", Some("/work/vendor"), 1),
                record("git log", Some("/work"), 1),
                record("git log", Some("/work"), 1),
            ],
        );
        picker.set_editor_query(
            "@目录树：/work　-@目录树：/work/vendor　-@退出码：0　-@cmd:git　-@次数：1".into(),
        );
        assert_eq!(picker.match_count(), 2);
        assert_eq!(picker.page_indices().collect::<Vec<_>>(), [0, 2]);
        assert_eq!(picker.selected_recall(), Some((4, "build".into())));
        let old = picker.copy_request(CopyPart::PageJson).unwrap();
        picker.apply_action(HistoryAction::ToggleFrequent);
        assert!(picker.copy_selected(&old).is_none());
        let groups = copied_page(&mut picker);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0]["runs"], 2);
        assert_eq!(groups[0]["cwd"], "/work");
        picker.set_query("@count:>=2 -@count:2 -@count:3");
        assert_eq!(picker.match_count(), 0);
        assert!(picker.copy_request(CopyPart::PageJson).is_none());
    }

    #[test]
    fn extending_exclusions_can_restore_results_and_rejected_edits_disable_actions() {
        let mut picker = session_picker(
            8,
            vec![
                record("cargo test", Some("/work"), 1),
                record("cargo test-next", Some("/work"), 10),
                record("echo -@cmd:git", None, 0),
            ],
        );
        picker.set_query("-@exit:1");
        assert_eq!(
            picker.selected_command().as_deref(),
            Some("cargo test-next")
        );
        picker.set_query("-@exit:10");
        assert_eq!(picker.selected_command().as_deref(), Some("cargo test"));
        picker.apply_action(HistoryAction::ToggleLiteral);
        picker.set_query("@-@cmd:git");
        assert_eq!(picker.selected_recall(), Some((8, "echo -@cmd:git".into())));
        let old = picker.copy_request(CopyPart::PageJson).unwrap();
        for bad in [
            "-@cmd:\"cargo test",
            "-@exit:",
            "-@exit:1\n0",
            "-@c\u{fffd}md:git",
            "-@tree:/\nwork",
        ] {
            picker.set_query(bad);
            assert!(picker.query_error().is_some(), "{bad:?}");
            assert!(picker.selected_recall().is_none());
            assert!(picker.copy_selected(&old).is_none());
            assert!(picker.copy_request(CopyPart::PageJson).is_none());
        }
        picker.set_query("-@cmd:\"cargo test\" -@cwd:unknown");
        assert_eq!(
            picker.selected_command().as_deref(),
            Some("cargo test-next")
        );
    }

    #[test]
    fn metadata_scopes_runs_before_grouping_paging_and_directory_controls() {
        let mut rows = vec![record("other", Some("/workbench"), 1); MAX_RESULTS + 1];
        rows.extend([
            record("build", Some("/work"), 0),
            record("test", Some("/work/src"), 2),
            record("build", Some("/work"), 1),
            record("build", Some("/work"), 2),
            record("check", Some("/work"), -1),
            record("no directory", None, 2),
            record("blank directory", Some(" "), 1),
        ]);
        let mut picker = session_picker(7, rows);
        picker.set_current_directory(Some("/work/src".into()));
        picker.apply_action(HistoryAction::ToggleFrequent);
        picker.set_query("@目录树：/work　@退出码：1..2");
        assert_eq!(picker.query(), "@目录树：/work @退出码：1..2");
        assert_eq!(picker.matching_runs(), 3);
        let hits = picker.page_rows().map(|(record, preview, runs)| {
            assert!(preview.matched.is_none());
            (record.command.as_str(), record.exit_code, runs)
        });
        assert_eq!(hits.collect::<Vec<_>>(), [("build", 1, 2), ("test", 2, 1)]);
        picker.apply_action(HistoryAction::ToggleDirectory);
        assert_eq!(picker.selected_recall(), Some((7, "test".into())));
        picker.apply_action(HistoryAction::SetStatus(HistoryStatus::Success));
        assert_eq!(picker.matching_runs(), 0);
        picker.apply_action(HistoryAction::Reset);
        picker.apply_action(HistoryAction::ToggleUnique);
        picker.set_query("@cwd:/work @exit:<0");
        assert_eq!(picker.selected_command().as_deref(), Some("check"));
        picker.set_query("@目录：unknown");
        assert_eq!(picker.match_count(), 2);
        picker.set_query("@exit:unknown");
        assert_eq!(picker.match_count(), 0);
        assert!(picker.query_error().is_none());
    }

    #[test]
    fn rejected_metadata_does_not_silently_select_a_different_directory() {
        let mut picker = session_picker(
            4,
            vec![
                record("other", Some("/my project"), 0),
                record("also other", Some("/myproject"), 0),
                record("keep", Some("/work"), 1),
            ],
        );
        picker.set_query("@tree:/work");
        picker.set_query("cargo　check");
        assert_eq!(picker.selected_recall(), Some((4, "keep".into())));
        for rejected in [
            r#"@cwd:"/my　project""#,
            "@cwd:\"/my\u{fffd}project\"",
            "@cwd:\"/my\nproject\"",
            "@ex\tit:0",
            "@ex\u{fffd}it:0",
            "@exit:1\u{fffd}0",
            "　@tree:/myproject",
            "　@目录树：/myproject",
            "\u{fffd}@exit:0",
            "@exit:0 编　译",
            &format!("@cwd:/{}", "a".repeat(MAX_HISTORY_QUERY_BYTES)),
        ] {
            let rebuilds = picker.rebuild_count;
            let copy = picker.copy_request(CopyPart::Command).unwrap();
            picker.set_query(rejected);
            assert_eq!(picker.query(), "@tree:/work");
            assert!(picker.query_error().is_some());
            assert!(picker.selected_recall().is_none());
            assert!(picker.copy_selected(&copy).is_none());
            picker.apply_action(HistoryAction::ToggleUnique);
            assert_eq!(picker.matching_runs(), 0);
            assert_eq!(picker.rebuild_count, rebuilds);
            picker.set_query("@tree:/work");
            assert_eq!(picker.selected_recall(), Some((4, "keep".into())));
        }
        picker.set_query("@exit:1\n");
        picker.apply_action(HistoryAction::Reset);
        assert!(picker.query_error().is_none());
        assert_eq!(picker.match_count(), 3);
    }

    #[test]
    fn metadata_edits_across_prefixes_match_full_rebuilds_on_all_pages() {
        for literal in [false, true] {
            let make_picker = || {
                let mut rows = vec![record("print @exit:10", Some("/w"), 1)];
                for n in 0..2 * MAX_RESULTS {
                    let command = format!("job-{n} 编译 src-{n}");
                    rows.extend(vec![record(&command, Some("/work"), 10); 1 + n % 3]);
                }
                let mut state = HistoryPickerState::new(rows);
                state.apply_action(HistoryAction::ToggleFrequent);
                if literal {
                    state.apply_action(HistoryAction::ToggleLiteral);
                }
                state
            };
            let mut edits = make_picker();
            let mut full = make_picker();
            for input in [
                "@exit:10 @cwd:/work 编译 src",
                "@count:>=2 @exit:10 编译 src",
                "@@exit:10",
                "@目录树：/work 编译",
            ] {
                edits.set_query("");
                for ch in input.chars() {
                    assert!(edits.push_query_text(&ch.to_string()));
                    full.set_query("");
                    full.set_query(edits.query());
                    assert_eq!(edits.query_error(), full.query_error());
                    assert_eq!(edits.matching_runs(), full.matching_runs());
                    edits.select_last();
                    full.select_last();
                    assert_eq!(edits.candidates, full.candidates, "{}", edits.query());
                }
            }
            assert_eq!(edits.match_count(), 2 * MAX_RESULTS);
        }
    }

    #[test]
    fn metadata_literal_previews_highlight_only_the_text_after_async_load() {
        let (mut picker, request) = HistoryPickerState::begin_load(9, None);
        picker.apply_action(HistoryAction::ToggleLiteral);
        picker.set_query("@tree:“/my project” @exit:1 目标");
        let command = format!("printf 目标 {}目标[42]", "界".repeat(300));
        let snapshot = HistorySnapshot {
            entries: vec![
                Arc::new(record(&command, Some("/my project"), 0)),
                Arc::new(record(&command, Some("/my project/sub"), 1)),
            ],
            older_not_loaded: true,
        };
        assert!(picker.finish_load(&request, &snapshot));
        assert!(picker.push_query_text("["));
        assert_eq!(picker.match_count(), 1);
        let (row, preview, _) = picker.page_rows().next().unwrap();
        assert!(Arc::ptr_eq(row, &snapshot.entries[1]));
        assert_eq!(&preview.text[preview.matched.unwrap()], "目标[");
        assert_eq!(picker.selected_recall(), Some((9, command)));
        let copy = picker.copy_request(CopyPart::Directory).unwrap();
        assert_eq!(
            picker.copy_selected(&copy).as_deref(),
            Some("/my project/sub")
        );
        assert!(picker.backspace());
        assert!(picker.copy_selected(&copy).is_none());
        picker.set_query("@tree:“/my project”");
        assert!(picker.page_rows().all(|(_, p, _)| p.matched.is_none()));
    }

    #[test]
    fn invalid_history_metadata_disables_recall_copy_and_stale_clicks_until_repaired() {
        let state = session_picker(
            3,
            vec![
                record("first", Some("/work"), 1),
                record("second", Some("/other"), 2),
            ],
        );
        let clicked = state.page_records().next().unwrap().clone();
        let copy = state.copy_request(CopyPart::Command).unwrap();
        let mut picker = Some(state);
        for invalid in [
            "@exit:",
            "@tree:relative",
            "@tree:/work @cwd:/work",
            "@count:3..2",
            "@count:1 @次数:2",
        ] {
            let state = picker.as_mut().unwrap();
            state.set_query(invalid);
            assert!(state.query_error().is_some());
            assert_eq!((state.match_count(), state.matching_runs()), (0, 0));
            assert!(state.selected_recall().is_none());
            assert!(state.copy_request(CopyPart::Command).is_none());
            assert!(state.copy_selected(&copy).is_none());
            assert!(accept_clicked_record(&mut picker, &clicked).is_none());
        }
        let state = picker.as_mut().unwrap();
        state.set_query("@exit:");
        assert!(state.push_query_text("2"));
        assert!(state.query_error().is_none());
        assert_eq!(state.selected_command().as_deref(), Some("second"));
        assert!(accept_clicked_record(&mut picker, &clicked).is_none());
        picker.as_mut().unwrap().set_query("@tree:/work");
        assert_eq!(
            accept_clicked_record(&mut picker, &clicked),
            Some((3, "first".into()))
        );
    }

    #[test]
    fn history_filter_help_keeps_the_page_and_escaped_literals_stay_searchable() {
        let command = "echo  @exit:1  @id:3 @time:5s";
        let mut state = HistoryPickerState::new(vec![record(command, None, 0); MAX_RESULTS + 1]);
        state.apply_action(HistoryAction::ToggleLiteral);
        for (query, matched) in [
            ("@@exit:1", "@exit:1"),
            ("@id:3 @time:5s", "@id:3 @time:5s"),
            ("  @id:3", "  @id:3"),
            ("@exit:0 @@exit:1", "@exit:1"),
        ] {
            state.set_query(query);
            let preview = state.page_rows().next().unwrap().1;
            assert_eq!(&preview.text[preview.matched.unwrap()], matched);
        }
        state.select_last();
        let rebuilds = state.rebuild_count;
        state.apply_action(HistoryAction::ToggleHelp);
        assert!(state.filter_help);
        assert_eq!(state.rebuild_count, rebuilds);
        assert_eq!(state.page_range().start, MAX_RESULTS);
        state.apply_action(HistoryAction::Reset);
        assert!(!state.filter_help);
        assert!(state.query().is_empty());
    }

    fn copied_page(state: &mut HistoryPickerState) -> Vec<serde_json::Value> {
        let request = state.copy_request(CopyPart::PageJson).unwrap();
        let text = state.copy_selected(&request).unwrap();
        let rows = serde_json::from_str(&text).unwrap();
        assert_eq!(state.copy_feedback(), Some(CopyFeedback::PageJson));
        rows
    }

    #[test]
    fn page_json_uses_unclipped_snapshot_text_and_explicit_nulls() {
        let command = format!("echo \"你好\" {}\\test", "x".repeat(400));
        let cwd = "/tmp/a \"quoted\" 目录";
        let mut row = record(&command, Some(cwd), -1);
        row.end_time_ms = Some(OPENED);
        let mut state = session_picker(
            9,
            vec![
                row,
                record("echo ignored\npayload", Some(cwd), 0),
                record("echo ok", Some("/bad\u{202e}path"), 0),
            ],
        );
        state.set_current_directory(Some("/never-export-this".into()));
        state.set_query("@cmd:echo");
        let rows = copied_page(&mut state);
        assert_eq!(
            rows,
            [
                serde_json::json!({"command":command,"cwd":cwd,"exit_code":-1,"end_time_ms":OPENED,"runs":1}),
                serde_json::json!({"command":"echo ok","cwd":null,"exit_code":0,"end_time_ms":null,"runs":1}),
            ]
        );
        assert_eq!(state.selected_recall(), Some((9, command)));
        assert_eq!(state.query(), "@cmd:echo");
    }

    #[test]
    fn page_json_respects_filter_group_and_page_order_and_retires_old_clicks() {
        let mut entries = Vec::new();
        for i in 0..=MAX_RESULTS {
            let cwd = format!("/project/{i}");
            entries.push(record("build", Some(&cwd), 1));
            entries.push(record("build", Some(&cwd), 2));
            entries.push(record("build", Some(&cwd), 0));
        }
        entries.push(record("build", Some("/project/5"), 3));
        let mut state = session_picker(7, entries);
        state.set_query("@exit:>0 @count:>=2");
        let rows = copied_page(&mut state);
        assert_eq!(rows.len(), MAX_RESULTS);
        assert!(rows
            .iter()
            .all(|row| row["runs"] == 1 && row["exit_code"] != 0));
        let old = state.copy_request(CopyPart::PageJson).unwrap();
        state.apply_action(HistoryAction::ToggleFrequent);
        assert!(state.copy_selected(&old).is_none());
        let rows = copied_page(&mut state);
        assert_eq!(rows.len(), MAX_RESULTS);
        assert_eq!(rows[0]["cwd"], "/project/5");
        assert_eq!(rows[0]["runs"], 3);
        assert_eq!(rows[0]["exit_code"], 1);
        assert_eq!(rows[1]["cwd"], "/project/0");
        let first = state.copy_request(CopyPart::PageJson).unwrap();
        state.apply_action(HistoryAction::NextPage);
        let last = copied_page(&mut state);
        assert_eq!(last.len(), 1);
        assert_eq!(last[0]["cwd"], format!("/project/{MAX_RESULTS}"));
        assert_eq!(last[0]["runs"], 2);
        assert!(state.copy_selected(&first).is_none());
        assert_eq!(state.copy_feedback(), Some(CopyFeedback::PageJson));
        state.apply_action(HistoryAction::PreviousPage);
        assert!(state.copy_selected(&first).is_none());
    }

    #[test]
    fn page_json_rejects_loading_invalid_empty_and_reopened_snapshots() {
        let snapshot = HistorySnapshot {
            entries: vec![Arc::new(record("build", Some("/work"), 0))],
            older_not_loaded: false,
        };
        let (mut state, load) = HistoryPickerState::begin_load(41, None);
        assert!(state.copy_request(CopyPart::PageJson).is_none());
        assert!(state.finish_load(&load, &snapshot));
        let first = state.copy_request(CopyPart::PageJson).unwrap();
        let (mut other, next_load) = HistoryPickerState::begin_load(41, None);
        assert!(other.finish_load(&next_load, &snapshot));
        assert!(other.copy_selected(&first).is_none());
        for input in ["@exit:", "missing", "bu\nild"] {
            state.set_editor_query(input.into());
            assert!(state.copy_request(CopyPart::PageJson).is_none());
            assert!(state.copy_selected(&first).is_none());
            assert_eq!(state.copy_feedback(), None);
        }
    }

    #[test]
    fn page_json_counts_escapes_and_refuses_partial_or_oversize_arrays() {
        use crate::block_hit_copy::MAX_COPY_BYTES;
        // Four rows stay within each command's length limit. Substituting
        // one quote adds exactly one escaped byte to the serialized array.
        let mut rows = vec![record("x", None, 0); 4];
        let overhead = HistoryPickerState::new(rows.clone())
            .page_json()
            .unwrap()
            .len()
            - rows.len();
        let budget = MAX_COPY_BYTES - overhead;
        let count = rows.len();
        for (i, row) in rows.iter_mut().enumerate() {
            row.command = "x".repeat(budget / count + usize::from(i < budget % count));
        }
        let mut exact = HistoryPickerState::new(rows.clone());
        let request = exact.copy_request(CopyPart::PageJson).unwrap();
        assert_eq!(exact.copy_selected(&request).unwrap().len(), MAX_COPY_BYTES);
        rows.last_mut().unwrap().command.replace_range(..1, "\"");
        let mut overflow = HistoryPickerState::new(rows);
        let request = overflow.copy_request(CopyPart::PageJson).unwrap();
        assert!(overflow.copy_selected(&request).is_none());
        assert_eq!(overflow.copy_feedback(), Some(CopyFeedback::PageTooLarge));
        let command = overflow.copy_request(CopyPart::Command).unwrap();
        assert!(overflow.copy_selected(&command).is_some());
    }

    #[test]
    fn copy_borrows_complete_command_and_original_directory_without_recalling() {
        let command = format!("printf {} 目标", "x".repeat(1024));
        let cwd = format!("/home/user/{}/my project ", "目录".repeat(80));
        let mut state = session_picker(41, vec![record(&command, Some(&cwd), 0)]);
        state.set_current_directory(Some("/elsewhere".into()));
        state.apply_action(HistoryAction::ToggleLiteral);
        state.set_query("目标");
        let (row, preview, _) = state.page_rows().next().unwrap();
        assert_ne!(preview.text, command);
        assert_eq!(&preview.text[preview.matched.unwrap()], "目标");
        assert_ne!(display_cwd(&cwd), cwd);
        let request = state.copy_request(CopyPart::Command).unwrap();
        assert!(Arc::ptr_eq(row, &request.record));
        let text = state.copy_selected(&request.clone()).unwrap();
        assert_eq!(text, command);
        assert_eq!(text.as_ptr(), request.record.command.as_ptr());
        assert_eq!(state.copy_feedback(), Some(CopyFeedback::Command));
        assert!(state.selected_has_directory());
        let directory = state.copy_request(CopyPart::Directory).unwrap();
        assert_eq!(
            state.copy_selected(&directory).as_deref(),
            Some(cwd.as_str())
        );
        assert_eq!(state.copy_feedback(), Some(CopyFeedback::Directory));
        assert_eq!(state.selected_recall(), Some((41, command)));
        assert_eq!(state.query(), "目标");
    }

    #[test]
    fn missing_or_rejected_history_directory_never_falls_back_to_current_pane() {
        for cwd in [None, Some(""), Some("   "), Some("/unsafe\npath")] {
            let mut state = HistoryPickerState::new(vec![record("ls", cwd, 0)]);
            state.set_current_directory(Some("/current".into()));
            assert!(!state.selected_has_directory());
            let request = state.copy_request(CopyPart::Directory).unwrap();
            assert_eq!(state.copy_selected(&request), None);
            assert_eq!(state.copy_feedback(), Some(CopyFeedback::NoDirectory));
            let command = state.copy_request(CopyPart::Command).unwrap();
            assert_eq!(state.copy_selected(&command).as_deref(), Some("ls"));
            assert_eq!(state.copy_feedback(), Some(CopyFeedback::Command));
            state.set_query("absent");
            assert!(!state.selected_has_directory());
            assert!(state.copy_request(CopyPart::Command).is_none());
            assert_eq!(state.copy_selected(&request), None);
            assert_eq!(state.copy_feedback(), None);
        }
    }

    #[test]
    fn copy_follows_ranked_groups_across_pages_and_rejects_returned_selection() {
        let mut entries = Vec::new();
        for i in 0..=MAX_RESULTS {
            let cwd = format!("/project/{i}");
            entries.push(record("build", Some(&cwd), 1));
            entries.push(record("build", Some(&cwd), 0));
        }
        let mut state = HistoryPickerState::new(entries);
        state.apply_action(HistoryAction::ToggleFrequent);
        assert_eq!(state.match_count(), MAX_RESULTS + 1);
        let first = state.copy_request(CopyPart::Command).unwrap();
        assert_eq!(state.copy_selected(&first).as_deref(), Some("build"));
        assert!(Arc::ptr_eq(&first.selection, &state.copy_identity()));
        state.apply_action(HistoryAction::NextPage);
        assert!(!Arc::ptr_eq(&first.selection, &state.copy_identity()));
        assert_eq!(state.copy_feedback(), None);
        let directory = state.copy_request(CopyPart::Directory).unwrap();
        let expected = format!("/project/{MAX_RESULTS}");
        assert_eq!(
            state.copy_selected(&directory).as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(state.copy_selected(&first), None);
        assert_eq!(state.copy_feedback(), Some(CopyFeedback::Directory));
        state.select_prev();
        state.select_next();
        assert_eq!(state.copy_selected(&directory), None);
        assert_eq!(state.copy_feedback(), None);
        state.apply_action(HistoryAction::PreviousPage);
        assert_eq!(state.copy_selected(&first), None);
    }

    #[test]
    fn copy_rejects_stale_query_filters_and_reopened_shared_snapshot() {
        let snapshot = HistorySnapshot {
            entries: vec![Arc::new(record("build", Some("/work"), 0))],
            older_not_loaded: false,
        };
        let (mut state, load) = HistoryPickerState::begin_load(41, None);
        assert!(state.finish_load(&load, &snapshot));
        let before_query = state.copy_request(CopyPart::Command).unwrap();
        assert_eq!(state.copy_selected(&before_query).as_deref(), Some("build"));
        state.set_query("build");
        assert_eq!(state.copy_feedback(), None);
        assert_eq!(state.copy_selected(&before_query), None);
        let before_filter = state.copy_request(CopyPart::Directory).unwrap();
        assert_eq!(
            state.copy_selected(&before_filter).as_deref(),
            Some("/work")
        );
        state.apply_action(HistoryAction::ToggleUnique);
        assert_eq!(state.copy_feedback(), None);
        assert_eq!(state.copy_selected(&before_filter), None);
        let old = state.copy_request(CopyPart::Command).unwrap();
        drop(state);
        let (mut reopened, load) = HistoryPickerState::begin_load(41, None);
        assert!(reopened.copy_request(CopyPart::Command).is_none());
        assert_eq!(reopened.copy_selected(&old), None);
        assert!(reopened.finish_load(&load, &snapshot));
        let current = reopened.copy_request(CopyPart::Directory).unwrap();
        assert!(Arc::ptr_eq(&old.record, &current.record));
        assert_eq!(reopened.copy_selected(&current).as_deref(), Some("/work"));
        assert_eq!(reopened.copy_selected(&old), None);
        assert_eq!(reopened.copy_feedback(), Some(CopyFeedback::Directory));
    }

    #[test]
    fn loading_preserves_new_query_and_filters_until_snapshot_arrives() {
        let (mut picker, request) = HistoryPickerState::begin_load(41, Some("/project".into()));
        assert!(picker.is_loading());
        assert!(picker.selected_command().is_none());
        picker.set_query("test");
        picker.apply_action(HistoryAction::ToggleDirectory);
        picker.apply_action(HistoryAction::SetStatus(HistoryStatus::Failed));
        picker.apply_action(HistoryAction::ToggleUnique);
        picker.apply_action(HistoryAction::ToggleFrequent);
        let snapshot = HistorySnapshot {
            entries: vec![
                Arc::new(record("cargo test", Some("/elsewhere"), 1)),
                Arc::new(record("cargo test", Some("/project"), 0)),
                Arc::new(record("cargo test", Some("/project"), 1)),
                Arc::new(record("cargo test", Some("/project"), 1)),
            ],
            older_not_loaded: true,
        };
        assert!(picker.finish_load(&request, &snapshot));
        assert!(!picker.is_loading());
        assert_eq!(picker.query(), "test");
        assert!(picker.directory_only());
        assert_eq!(picker.status(), HistoryStatus::Failed);
        assert!(picker.unique());
        assert!(picker.frequent());
        assert!(picker.older_not_loaded());
        assert_eq!(picker.match_count(), 1);
        assert_eq!(picker.matching_runs(), 2);
        assert_eq!(picker.page_rows().next().unwrap().2, 2);
        assert_eq!(picker.selected_command().as_deref(), Some("cargo test"));
        assert_eq!(picker.selected_recall(), Some((41, "cargo test".into())));
        assert!(Arc::ptr_eq(
            picker.page_records().next().unwrap(),
            &snapshot.entries[2]
        ));
        assert!(!picker.finish_load(&request, &HistorySnapshot::default()));
        assert_eq!(
            picker.match_count(),
            1,
            "duplicate reply cannot clear results"
        );
    }

    #[test]
    fn closed_or_reopened_picker_rejects_the_previous_load() {
        let (old, stale) = HistoryPickerState::begin_load(41, None);
        drop(old);
        assert_eq!(
            stale.strong_count(),
            0,
            "queued worker can skip a closed picker"
        );
        let (mut current, request) = HistoryPickerState::begin_load(73, None);
        current.set_query("draft");
        assert!(!current.finish_load(&stale, &HistorySnapshot::default()));
        assert!(current.is_loading());
        assert_eq!(current.query(), "draft");
        assert!(current.finish_load(&request, &HistorySnapshot::default()));
        assert!(!current.is_loading());
    }

    #[test]
    fn closing_while_waiting_for_read_admission_never_starts_disk_io() {
        use std::future::Future;
        use std::task::{Context, Poll};
        let permit = iced::futures::executor::block_on(Arc::clone(&HISTORY_LOAD_GATE).lock_owned());
        let (picker, request) = HistoryPickerState::begin_load(41, None);
        let mut load = std::pin::pin!(load_snapshot_async("unused".into(), request));
        let mut context = Context::from_waker(iced::futures::task::noop_waker_ref());
        assert!(load.as_mut().poll(&mut context).is_pending());
        drop(picker);
        drop(permit);
        // No Tokio runtime exists in this test: reaching spawn_blocking would
        // panic, so completion proves the retired waiter skipped the reader.
        let Poll::Ready(snapshot) = load.as_mut().poll(&mut context) else {
            panic!("retired load should finish after admission");
        };
        assert!(snapshot.entries.is_empty());
    }

    #[test]
    fn sanitized_command_trims_and_rejects_unsafe_text() {
        assert_eq!(sanitized_command("  cargo test  "), Some("cargo test"));
        assert_eq!(sanitized_command(""), None);
        assert_eq!(sanitized_command("   "), None);
        // Multiline reconstructions (heredocs) cannot be replayed into one
        // prompt line and the family history format rejects control bytes.
        assert_eq!(sanitized_command("cat <<EOF\nhello\nEOF"), None);
        assert_eq!(sanitized_command("printf \u{7}"), None);
        assert_eq!(sanitized_command("printf safe\u{202e}txt"), None);
        assert_eq!(sanitized_command("printf ok\u{fffd}"), None);
        assert_eq!(sanitized_command("echo\u{00a0}not-a-separator"), None);
        assert_eq!(
            sanitized_command(&"x".repeat(MAX_SHARED_HISTORY_COMMAND_BYTES + 1)),
            None
        );
    }

    /// The JSONL index is a family-shared file: anything the core writer
    /// accepts has to survive frost's read side, or frost silently hides
    /// records that are present and well-formed on disk (and a record frost
    /// writes has to be readable by the siblings for the same reason).
    #[test]
    fn every_record_the_core_writer_accepts_survives_the_picker() {
        // The writer's own bounds: command <= MAX_REVIEW_INPUT_BYTES, cwd <=
        // 16 KiB.
        assert_eq!(
            MAX_SHARED_HISTORY_COMMAND_BYTES,
            jterm_core::review_input::MAX_REVIEW_INPUT_BYTES
        );
        let command = "e".repeat(jterm_core::review_input::MAX_REVIEW_INPUT_BYTES);
        let cwd = format!("/{}", "d".repeat(16 * 1024 - 1));
        assert_eq!(sanitized_command(&command), Some(command.as_str()));
        assert_eq!(sanitized_cwd(&cwd), Some(cwd.as_str()));
        let state = HistoryPickerState::new(vec![record(&command, Some(&cwd), 0)]);
        assert_eq!(state.entries.len(), 1);
        assert_eq!(state.entries[0].cwd.as_deref(), Some(cwd.as_str()));
    }

    #[test]
    fn display_command_truncates_only_over_long_lines() {
        assert_eq!(display_command("cargo test"), "cargo test");
        let long = "x".repeat(500);
        let shown = display_command(&long);
        assert_eq!(shown.chars().count(), 120);
        assert!(shown.ends_with('…'));
        assert_eq!(display_command("safe\u{202e}hidden"), "safe\\u{202E}hidden");
    }

    #[test]
    fn command_labels_truncate_at_complete_escape_boundaries() {
        let prefix = "界".repeat(116);
        assert_eq!(
            display_command(&format!("{prefix}\u{202e}tail")),
            format!("{prefix}…")
        );
        let exact = "界".repeat(112);
        assert_eq!(
            display_command(&format!("{exact}\u{202e}")),
            format!("{exact}\\u{{202E}}")
        );
        assert_eq!(
            display_command(&format!("{exact}\u{202e}x")),
            format!("{exact}…")
        );
        let long = "🙂".repeat(120);
        assert_eq!(display_command(&long), long);
        assert_eq!(
            display_command(&format!("{long}x")),
            format!("{}…", "🙂".repeat(119))
        );
    }

    #[test]
    fn display_cwd_escapes_spoofing_and_truncates() {
        assert_eq!(display_cwd("/tmp/frost"), "/tmp/frost");
        assert_eq!(display_cwd("/tmp/\u{202e}spoof"), "/tmp/\\u{202E}spoof");
        let long = format!("/{}", "x".repeat(400));
        let shown = display_cwd(&long);
        assert_eq!(shown.chars().count(), 80);
        assert!(shown.ends_with('…'));
        assert!(!shown.contains('\u{202e}'));
        let prefix = format!("/{}", "界".repeat(75));
        assert_eq!(
            display_cwd(&format!("{prefix}\u{202e}tail")),
            format!("{prefix}…")
        );
        let wide = display_cwd(&format!("/{}", "🙂".repeat(80)));
        assert_eq!(wide, format!("/{}…", "🙂".repeat(63)));
        assert_eq!(wide.len(), 256);
    }

    #[test]
    fn constructor_drops_unsafe_commands_and_untrusted_cwds() {
        let state = HistoryPickerState::new(vec![
            record("echo safe\u{2066}hidden", Some("/tmp"), 0),
            record("cargo test", Some("/tmp/\u{202e}spoof"), 0),
        ]);
        assert_eq!(state.entries.len(), 1);
        assert_eq!(state.entries[0].command, "cargo test");
        assert_eq!(state.entries[0].cwd, None);
        assert_eq!(state.selected_command().as_deref(), Some("cargo test"));
        assert_eq!(sanitized_cwd("/tmp/\u{fffd}spoof"), None);
    }

    #[test]
    fn empty_query_keeps_newest_first_order() {
        let state = HistoryPickerState::new(vec![
            record("newest", None, 0),
            record("middle", None, 0),
            record("oldest", None, 0),
        ]);
        let commands: Vec<&str> = state
            .filtered()
            .iter()
            .map(|r| r.command.as_str())
            .collect();
        assert_eq!(commands, vec!["newest", "middle", "oldest"]);
    }

    #[test]
    fn extending_history_query_can_promote_hits_beyond_the_visible_cap() {
        let mut entries: Vec<_> = (0..MAX_RESULTS + 5)
            .map(|i| record("build", Some("/home"), i as i32))
            .collect();
        entries.push(record("build", Some("/目标X"), 77));
        entries.push(record("BUILD", Some("/目标X"), 88));
        let mut picker = HistoryPickerState::new(entries);
        picker.set_query("build");
        assert_eq!(
            picker.page_indices().collect::<Vec<_>>(),
            (0..MAX_RESULTS).collect::<Vec<_>>()
        );
        assert_eq!(picker.candidates.len(), MAX_RESULTS + 7);
        picker.set_query("build 目标");
        assert_eq!(picker.candidates.len(), 2);
        picker.set_query("build 目标X");
        assert_eq!(picker.filtered().len(), 1);
        assert_eq!(picker.filtered()[0].exit_code, 77);
        picker.set_query("build 目标XYZ");
        assert!(picker.filtered().is_empty());
        picker.set_query("build");
        assert_eq!(
            picker.page_indices().collect::<Vec<_>>(),
            (0..MAX_RESULTS).collect::<Vec<_>>()
        );
        picker.set_query("");
        assert_eq!(
            picker.page_indices().collect::<Vec<_>>(),
            (0..MAX_RESULTS).collect::<Vec<_>>()
        );
    }

    #[test]
    fn literal_mode_requires_a_contiguous_case_sensitive_command_match() {
        let mut picker = HistoryPickerState::new(vec![
            record("ls", Some("/work/cargo test"), 0),
            record("cargo nextest", None, 0),
            record("Cargo test", None, 0),
            record("cargo  test", None, 0),
            record("cargo test --lib", None, 0),
        ]);
        picker.set_query("cargo test");
        assert!(picker.match_count() > 1);
        picker.apply_action(HistoryAction::ToggleLiteral);
        assert_eq!(picker.match_count(), 1);
        assert_eq!(
            picker.selected_command().as_deref(),
            Some("cargo test --lib")
        );
        picker.set_query("cargo.*");
        assert_eq!(picker.match_count(), 0);
        picker.set_query("cargo test");
        picker.apply_action(HistoryAction::ToggleLiteral);
        assert!(picker.match_count() > 1);
        assert_eq!(picker.query(), "cargo test");
        picker.apply_action(HistoryAction::ToggleLiteral);
        picker.apply_action(HistoryAction::Reset);
        assert!(!picker.literal());
        assert_eq!(picker.match_count(), 5);
        assert!(picker.query().is_empty());
    }

    #[test]
    fn regex_toggles_are_exclusive_and_extensions_can_restore_rows() {
        use HistoryAction::*;
        let mut state = session_picker(
            4,
            vec![
                record("other", Some("/cargo"), 1),
                record("Cargo test", None, 1),
                record("cargo test", None, 0),
                record("cargo.*", None, 1),
            ],
        );
        state.set_query("cargo.*");
        state.apply_action(ToggleLiteral);
        assert_eq!(state.match_count(), 1);
        state.apply_action(HistoryAction::ctrl_filter("E").unwrap());
        assert!(state.regex() && !state.literal());
        assert_eq!(state.match_count(), 2);
        state.apply_action(ToggleLiteral);
        assert!(state.literal() && !state.regex());
        assert_eq!(state.match_count(), 1);
        state.apply_action(ToggleRegex);
        state.set_query("^cargo test$");
        assert_eq!(state.match_count(), 1);
        assert!(state.push_query_text("|^Cargo"));
        assert_eq!(state.match_count(), 2);
        assert_eq!(state.selected_recall(), Some((4, "Cargo test".into())));
        state.set_query("(?i)cargo");
        assert_eq!(state.match_count(), 3);
        state.set_query("cargo");
        state.apply_action(HistoryAction::ctrl_filter("e").unwrap());
        assert!(!state.literal() && !state.regex());
        assert_eq!(state.query(), "cargo");
        assert_eq!(state.match_count(), 4);
        state.apply_action(ToggleRegex);
        state.apply_action(Reset);
        assert!(!state.literal() && !state.regex());
        assert!(state.query().is_empty());
    }

    #[test]
    fn regex_highlights_original_text_and_reuses_complete_commands() {
        let command = format!("printf '{}构建CAFÉ-42 结束'", "界".repeat(600));
        let mut state = session_picker(
            7,
            vec![
                record(&command, Some("/work"), 1),
                record("echo @count:4", Some("/work"), 1),
                record("other", Some("/work/构建café-42"), 0),
            ],
        );
        state.apply_action(HistoryAction::ToggleRegex);
        state.set_query(r"@tree:/work (?i)构建café-\d+");
        assert_eq!(state.match_count(), 1);
        let (_, preview, _) = state.page_rows().next().unwrap();
        assert!(preview.text.starts_with("printf '"));
        assert!(preview.text.chars().count() <= MAX_DISPLAY_CHARS);
        assert_eq!(&preview.text[preview.matched.unwrap()], "构建CAFÉ-42");
        let copy = state.copy_request(CopyPart::Command).unwrap();
        assert_eq!(
            state.copy_selected(&copy).as_deref(),
            Some(command.as_str())
        );
        assert_eq!(state.selected_recall(), Some((7, command)));
        state.set_query(r"@exit:1 @@count:\d+$");
        assert_eq!(state.match_count(), 1);
        let preview = state.page_rows().next().unwrap().1;
        assert_eq!(&preview.text[preview.matched.unwrap()], "@count:4");
        state.set_query("^|构建");
        assert_eq!(state.match_count(), 1);
        state.set_query("^$|^");
        assert!(state.query_error().is_none());
        assert_eq!(state.match_count(), 0);
        state.set_query("@exit:1");
        assert_eq!(state.match_count(), 2);
        assert!(state.page_rows().all(|(_, p, _)| p.matched.is_none()));
    }

    #[test]
    fn regex_filters_before_pagination_and_frequency_even_after_async_load() {
        let (mut state, request) = HistoryPickerState::begin_load(5, None);
        state.apply_action(HistoryAction::ToggleRegex);
        state.set_query(r"@次数：>=2　@exit:1 ^构建-\d+$");
        let other = Arc::new(record("other", None, 1));
        let mut entries = vec![other; MAX_RESULTS + 4];
        for n in 0..=MAX_RESULTS {
            let row = Arc::new(record(&format!("构建-{n}"), None, 1));
            entries.extend([row.clone(), row]);
        }
        entries.push(entries.last().unwrap().clone());
        entries.push(Arc::new(record("构建-0", None, 0)));
        assert!(state.finish_load(
            &request,
            &HistorySnapshot {
                entries,
                older_not_loaded: false
            }
        ));
        assert_eq!(state.match_count(), 2 * (MAX_RESULTS + 1) + 1);
        assert_eq!(state.selected_recall(), Some((5, "构建-0".into())));
        state.apply_action(HistoryAction::ToggleUnique);
        assert_eq!(state.match_count(), MAX_RESULTS + 1);
        state.apply_action(HistoryAction::NextPage);
        let last = format!("构建-{MAX_RESULTS}");
        assert_eq!(state.selected_command().as_deref(), Some(last.as_str()));
        state.apply_action(HistoryAction::ToggleFrequent);
        assert_eq!(state.matching_runs(), 2 * (MAX_RESULTS + 1) + 1);
        assert_eq!(state.selected_command(), Some(last));
        assert_eq!(state.page_rows().next().unwrap().2, 3);
    }

    #[test]
    fn regex_errors_and_cumulative_scan_limit_never_expose_partial_results() {
        let long = "x".repeat(4200);
        let state = session_picker(
            3,
            vec![
                record("ok", Some("/work"), 0),
                record(&long, Some("/a"), 0),
                record(&long, Some("/b"), 0),
            ],
        );
        let mut picker = Some(state);
        picker
            .as_mut()
            .unwrap()
            .apply_action(HistoryAction::ToggleRegex);
        for (bad, reason) in [
            ("[", "unclosed character class"),
            (r"\w{10000}", "compiler limit"),
            // Each 4,200-byte row fits separately. Repeated empty matches
            // must share a single budget, including the earlier valid row.
            ("^ok|a*", "scan limit"),
        ] {
            let state = picker.as_mut().unwrap();
            state.set_query("^ok");
            let click = state.page_records().next().unwrap().clone();
            let copy = state.copy_request(CopyPart::Command).unwrap();
            state.set_query(bad);
            assert!(state.query_error().unwrap().contains(reason), "{bad}");
            assert_eq!((state.match_count(), state.matching_runs()), (0, 0));
            assert!(state.copy_request(CopyPart::Command).is_none());
            assert!(state.copy_selected(&copy).is_none());
            assert!(state.selected_recall().is_none());
            assert!(accept_clicked_record(&mut picker, &click).is_none());
        }
        let state = picker.as_mut().unwrap();
        state.set_query("@cwd:/work ^ok|a*");
        assert_eq!(state.selected_recall(), Some((3, "ok".into())));
        let click = state.page_records().next().unwrap().clone();
        state.set_query("^x");
        assert_eq!(state.match_count(), 2);
        assert!(accept_clicked_record(&mut picker, &click).is_none());
        let state = picker.as_mut().unwrap();
        state.set_query("x".repeat(MAX_HISTORY_QUERY_BYTES + 1));
        assert!(state.query_error().is_some());
        assert!(state.selected_recall().is_none());
        state.set_query("^ok");
        assert_eq!(state.selected_recall(), Some((3, "ok".into())));
    }

    #[test]
    fn literal_extension_can_move_the_hit_and_recall_the_complete_command() {
        let command = format!("printf '目标 {}目标[42] 结束'", "界".repeat(500));
        let mut picker = session_picker(7, vec![record(&command, None, 0)]);
        picker.apply_action(HistoryAction::ToggleLiteral);
        picker.set_query("目");
        picker.set_query("目标[");
        let (row, preview, _) = picker.page_rows().next().unwrap();
        assert!(preview.text.starts_with("printf '目标"));
        assert!(preview.text.contains("…"));
        assert!(preview.text.ends_with("目标[42] 结束'"));
        assert!(preview.text.chars().count() <= MAX_DISPLAY_CHARS);
        assert_eq!(&preview.text[preview.matched.unwrap()], "目标[");
        assert_eq!(row.command, command);
        picker.backspace();
        let preview = picker.page_rows().next().unwrap().1;
        assert_eq!(preview.text, display_command(&command));
        assert_eq!(
            preview.matched,
            command
                .find("目标")
                .map(|start| start..start + "目标".len())
        );
        picker.set_query("目标[42]");
        assert_eq!(picker.selected_recall(), Some((7, command.clone())));
        let clicked = picker.page_rows().next().unwrap().0.clone();
        assert_eq!(
            accept_clicked_record(&mut Some(picker), &clicked),
            Some((7, command))
        );
    }

    #[test]
    fn literal_preview_prioritizes_the_match_over_surrounding_context() {
        for len in [78, 80, 90, 91, 500] {
            let query = "界".repeat(len);
            let command = format!("echo {}{query} --next", "x".repeat(180));
            let preview = literal_preview(&command, command.find(&query).unwrap(), &query);
            assert!(preview.text.starts_with("echo "));
            assert_eq!(
                &preview.text[preview.matched.unwrap()],
                "界".repeat(len.min(90))
            );
            assert!(preview.text.chars().count() <= MAX_DISPLAY_CHARS);
        }
    }

    #[test]
    fn literal_highlight_skips_a_false_match_at_the_join_and_keeps_the_real_ellipsis() {
        // The 28th scalar, inserted ellipsis and first context scalar also
        // spell the query. Only the later occurrence exists in the command.
        let command = format!(
            "{}甲{}乙{}甲…乙",
            "🙂".repeat(27),
            "界".repeat(500),
            "x".repeat(11)
        );
        let mut state = HistoryPickerState::new(vec![record(&command, None, 0)]);
        state.apply_action(HistoryAction::ToggleLiteral);
        state.set_query("甲…乙");
        let preview = state.page_rows().next().unwrap().1;
        let matched = preview.matched.unwrap();
        assert_eq!(&preview.text[matched.clone()], state.query());
        assert!(preview.text.find(state.query()).unwrap() < matched.start);
        assert_eq!(matched.end, preview.text.len());
        let request = state.copy_request(CopyPart::Command).unwrap();
        assert_eq!(
            state.copy_selected(&request).as_deref(),
            Some(command.as_str())
        );
    }

    #[test]
    fn literal_highlight_distinguishes_real_and_generated_trailing_ellipses() {
        let prefix = "界".repeat(300);
        let query = format!("{}…", "🙂".repeat(90));
        for suffix in ["", "more"] {
            let command = format!("{prefix}{query}{suffix}");
            let preview = literal_preview(&command, prefix.len(), &query);
            assert!(preview.text.ends_with('…'));
            let expected = if suffix.is_empty() {
                query.as_str()
            } else {
                query.strip_suffix('…').unwrap()
            };
            assert_eq!(&preview.text[preview.matched.unwrap()], expected);
        }
        let command = format!("{}…", "界".repeat(119));
        let preview = literal_preview(&command, command.len() - '…'.len_utf8(), "…");
        assert_eq!(&preview.text[preview.matched.unwrap()], "…");
    }

    #[test]
    fn fuzzy_and_empty_literal_queries_leave_the_preview_unmarked() {
        let command = "echo abc";
        let mut state = HistoryPickerState::new(vec![record(command, Some("/project"), 0)]);
        state.set_query("abc");
        let preview = state.page_rows().next().unwrap().1;
        assert_eq!(preview.text, command);
        assert!(preview.matched.is_none());
        state.set_query("");
        state.apply_action(HistoryAction::ToggleLiteral);
        let preview = state.page_rows().next().unwrap().1;
        assert_eq!(preview.text, command);
        assert!(preview.matched.is_none());
    }

    #[test]
    fn literal_mode_survives_async_load_and_keeps_recent_filtered_pages_in_order() {
        let (mut picker, request) = HistoryPickerState::begin_load(3, Some("/work".into()));
        picker.apply_action(HistoryAction::ToggleDirectory);
        picker.apply_action(HistoryAction::SetStatus(HistoryStatus::Failed));
        picker.apply_action(HistoryAction::ToggleUnique);
        picker.apply_action(HistoryAction::ToggleLiteral);
        picker.set_query("--feature=");
        let mut entries = vec![
            Arc::new(record("build --feature=ignore", Some("/work"), 0)),
            Arc::new(record("build --feature=other", Some("/other"), 1)),
        ];
        for n in 0..=MAX_RESULTS {
            let row = Arc::new(record(&format!("build --feature={n}"), Some("/work"), 1));
            entries.extend([row.clone(), row]);
        }
        assert!(picker.finish_load(
            &request,
            &HistorySnapshot {
                entries,
                older_not_loaded: true
            }
        ));
        assert_eq!(picker.match_count(), MAX_RESULTS + 1);
        assert!(!picker.tail_unranked);
        picker.apply_action(HistoryAction::NextPage);
        assert_eq!(
            picker.selected_command().unwrap(),
            format!("build --feature={MAX_RESULTS}")
        );
        picker.set_query("--feature=1");
        assert_eq!(picker.page_range().start, 0);
        assert_eq!(picker.selected_command().unwrap(), "build --feature=1");
        picker.set_query("--feature=1\u{202e}bad");
        assert_eq!(picker.query(), "--feature=1");
    }

    #[test]
    fn history_load_and_filters_replace_candidates_even_after_zero_hits() {
        let (mut picker, request) = HistoryPickerState::begin_load(1, Some("/甲".into()));
        picker.set_query("编");
        let snapshot = HistorySnapshot {
            entries: vec![
                Arc::new(record("编译", Some("/甲"), 0)),
                Arc::new(record("编译", Some("/乙"), 1)),
                Arc::new(record("编译", Some("/乙"), 1)),
            ],
            ..Default::default()
        };
        assert!(picker.finish_load(&request, &snapshot));
        picker.apply_action(HistoryAction::ToggleDirectory);
        picker.set_query("编译 乙");
        assert_eq!(picker.match_count(), 0);
        picker.set_current_directory(Some("/乙".into()));
        assert_eq!(picker.match_count(), 2);
        picker.apply_action(HistoryAction::ToggleUnique);
        assert_eq!(picker.match_count(), 1);
        picker.apply_action(HistoryAction::SetStatus(HistoryStatus::Success));
        assert_eq!(picker.match_count(), 0);
        picker.apply_action(HistoryAction::Reset);
        assert_eq!(picker.match_count(), 3);
        picker.set_query("编译 甲");
        assert_eq!(picker.match_count(), 1);
        assert!(picker.backspace());
        assert_eq!(picker.match_count(), 3);
    }

    #[test]
    fn fuzzy_query_drops_non_matches_and_ranks_ties_by_recency() {
        let mut state = HistoryPickerState::new(vec![
            record("cargo test", None, 0),
            record("git status", None, 0),
            record("cargo test", None, 1),
        ]);
        state.set_query("cargo");
        let filtered = state.filtered();
        assert_eq!(filtered.len(), 2);
        // Identical haystacks score identically; the stable sort keeps the
        // newer record first.
        assert_eq!(filtered[0].exit_code, 0);
        assert_eq!(filtered[1].exit_code, 1);
    }

    #[test]
    fn clicked_history_record_requires_current_open_snapshot_and_is_one_shot() {
        let state = session_picker(41, vec![record("cargo test", None, 0)]);
        let clicked = state.page_records().next().unwrap().clone();
        let keyboard = state.selected_recall();
        let mut picker = Some(state);
        assert_eq!(accept_clicked_record(&mut picker, &clicked), keyboard);
        assert!(picker.is_none());
        assert!(accept_clicked_record(&mut picker, &clicked).is_none());
        picker = Some(session_picker(73, vec![record("cargo test", None, 0)]));
        assert!(accept_clicked_record(&mut picker, &clicked).is_none());
        assert!(picker.is_some());
        let reopened = picker
            .as_ref()
            .unwrap()
            .page_records()
            .next()
            .unwrap()
            .clone();
        assert_eq!(
            accept_clicked_record(&mut picker, &reopened),
            Some((73, "cargo test".into()))
        );
    }

    #[test]
    fn clicked_history_record_survives_query_edit_but_not_explicit_close() {
        let mut picker = Some(session_picker(41, vec![record("cargo test", None, 0)]));
        let clicked = picker
            .as_ref()
            .unwrap()
            .page_records()
            .next()
            .unwrap()
            .clone();
        picker.as_mut().unwrap().set_query("not matching");
        assert!(picker.as_ref().unwrap().filtered().is_empty());
        assert_eq!(
            accept_clicked_record(&mut picker, &clicked),
            Some((41, "cargo test".into()))
        );
        let state = HistoryPickerState::new(vec![record("git status", None, 0)]);
        let closed = state.page_records().next().unwrap().clone();
        drop(state);
        assert!(accept_clicked_record(&mut picker, &closed).is_none());
    }

    #[test]
    fn asynchronous_history_recall_keeps_the_opening_session_for_keyboard_and_mouse() {
        let (mut state, request) = HistoryPickerState::begin_load(41, Some("/work/a".into()));
        state.set_query("cargo");
        let snapshot = HistorySnapshot {
            entries: vec![Arc::new(record("cargo test", Some("/work/a"), 0))],
            older_not_loaded: false,
        };
        assert!(state.finish_load(&request, &snapshot));
        // The opening pane may have exited and its vector slot may now hold
        // another session. Neither acceptance route resolves a new active id.
        let remaining_session_ids = [73];
        let keyboard = state.selected_recall().unwrap();
        assert_eq!(keyboard, (41, "cargo test".into()));
        assert!(!remaining_session_ids.contains(&keyboard.0));
        let clicked = state.page_records().next().unwrap().clone();
        state.set_query("no match");
        let mut picker = Some(state);
        assert_eq!(accept_clicked_record(&mut picker, &clicked), Some(keyboard));
        assert!(picker.is_none());
    }

    #[test]
    fn unbound_loader_snapshot_cannot_recall_into_an_arbitrary_session() {
        let state = HistoryPickerState::new(vec![record("cargo test", None, 0)]);
        assert!(state.selected_recall().is_none());
        let clicked = state.page_records().next().unwrap().clone();
        let mut picker = Some(state);
        assert!(accept_clicked_record(&mut picker, &clicked).is_none());
        assert!(picker.is_some());
    }

    #[test]
    fn history_keyboard_and_click_dispatch_the_pinned_session_before_revalidation() {
        let source = include_str!("main.rs");
        let handler = source
            .split_once("            Message::HistoryPickerAccept(record) => {")
            .unwrap()
            .1
            .split_once("            Message::WorkflowPickerInput(")
            .unwrap()
            .0;
        assert!(
            handler.find("accept_clicked_record(").unwrap()
                < handler
                    .find("self.recall_into_session(id, command)")
                    .unwrap()
        );
        assert!(!handler.contains("record.command"));
        assert!(!handler.contains("recall_into_active_pane"));
        assert!(handler.contains("None => Task::none()"));
        let keyboard = source
            .split_once("    fn handle_history_picker_key(")
            .unwrap()
            .1
            .split_once("    fn history_picker_snap_task(")
            .unwrap()
            .0;
        assert!(keyboard.contains("state.selected_recall()"));
        assert!(keyboard.contains("self.recall_into_session(id, command)"));
        assert!(!keyboard.contains("recall_into_active_pane"));
        let delivery = source
            .split_once("            Message::PromptRecall(view, command) => {")
            .unwrap()
            .1
            .split_once("            Message::Resized(size)")
            .unwrap()
            .0;
        assert!(delivery.contains("self.session_prompt_replace_ready(id)"));
        assert!(!delivery.contains("self.active"));
    }

    #[test]
    fn shared_click_payload_preserves_full_snapshot_without_copying_command_bytes() {
        let command = format!(
            "printf {}",
            "x".repeat(MAX_SHARED_HISTORY_COMMAND_BYTES - 7)
        );
        let mut state = HistoryPickerState::new(vec![record(&command, Some("/work/frost"), 0)]);
        let first = state.page_records().next().unwrap().clone();
        let second = state.page_records().next().unwrap().clone();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(first.command.as_ptr(), state.entries[0].command.as_ptr());
        assert_eq!(first.command, command);
        assert!(display_command(&first.command).len() < first.command.len());
        state.set_query("unmatched");
        assert!(state.page_records().next().is_none());
        drop(state);
        assert_eq!(
            first.command, command,
            "a queued click cannot retarget another row"
        );
        assert_eq!(first.cwd.as_deref(), Some("/work/frost"));
    }

    #[test]
    fn fuzzy_work_budget_preserves_ordinary_scoring() {
        let query = "a".repeat(256);
        let at_limit = record(&"a".repeat(250), Some("/work"), 0);
        assert_eq!(
            fuzzy_dp_work(&at_limit, &query),
            Some(MAX_HISTORY_FUZZY_WORK)
        );
        let over = record(&"a".repeat(251), Some("/work"), 0);
        assert_eq!(fuzzy_dp_work(&over, &query), None);
        let mut state = HistoryPickerState::new(vec![
            record("cargo test", Some("/work/frost"), 0),
            record("cat config", None, 0),
            record("git status", None, 0),
        ]);
        state.set_query("ct");
        let matcher = SkimMatcherV2::default();
        let mut reference: Vec<_> = state
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                let text = match entry.cwd.as_deref() {
                    Some(cwd) => format!("{} {cwd}", entry.command),
                    None => entry.command.clone(),
                };
                matcher.fuzzy_match(&text, "ct").map(|score| (score, index))
            })
            .collect();
        reference.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        assert_eq!(
            state.page_indices().collect::<Vec<_>>(),
            reference
                .into_iter()
                .map(|(_, index)| index)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn fuzzy_budget_counts_only_matching_rows_and_restores_scores_for_selective_queries() {
        // 1,024 bytes per row times a 64-byte query is the exact per-row limit.
        let n = MAX_HISTORY_QUERY_WORK / MAX_HISTORY_FUZZY_WORK;
        let query = "a".repeat(64);
        let command = format!("{}{}", "b".repeat(960), query);
        let mut rows = vec![record(&command, None, 0); n];
        rows.push(record(&command, None, 1));
        let mut state = HistoryPickerState::new(rows);
        let linear = state.linear_matcher.fuzzy_match(&command, &query).unwrap();
        let exact = state.matcher.fuzzy_match(&command, &query).unwrap();
        assert_ne!(exact, linear);
        state.set_query(&query);
        assert_eq!(state.match_count(), n + 1);
        assert!(!state.fuzzy_scores_fit());
        assert!(state.candidates.iter().all(|row| row.score == linear));

        state.apply_action(HistoryAction::SetStatus(HistoryStatus::Success));
        assert_eq!(state.match_count(), n);
        assert!(state.fuzzy_scores_fit());
        assert!(state.candidates.iter().all(|row| row.score == exact));

        // A metadata prefix narrows candidates without consuming any of
        // the text matcher's per-row or per-query work budget.
        state.apply_action(HistoryAction::Reset);
        state.set_query(format!("@exit:0 {query}"));
        assert_eq!(state.match_count(), n);
        assert!(state.candidates.iter().all(|row| row.score == exact));

        // Only one of the matching rows needs its score refined. A long
        // directory puts the other one beyond the per-record limit.
        let miss = "b".repeat(1024);
        let mut rows = vec![record(&miss, None, 0); n];
        rows.push(record(&command, None, 0));
        let cwd = format!("/{}{}", "b".repeat(1024), query);
        rows.push(record("cd", Some(&cwd), 0));
        let mut state = HistoryPickerState::new(rows);
        state.set_query(&query);
        let long = state
            .linear_matcher
            .fuzzy_match(&format!("cd {cwd}"), &query)
            .unwrap();
        let mut scores: Vec<_> = state
            .candidates
            .iter()
            .map(|h| (h.index, h.score))
            .collect();
        scores.sort_unstable();
        assert_eq!(scores, [(n, exact), (n + 1, long)]);
    }

    #[test]
    fn long_fuzzy_query_keeps_the_same_group_order_across_edits_and_pages() {
        let token = "x".repeat(96);
        let padding = "z".repeat(256);
        let ranked = |incremental: bool| {
            let mut entries = vec![record(&format!("run{token}"), Some("/other"), 0)];
            for i in 0..72 {
                // Vary the prefix score so the first edit reorders the snapshot.
                let gap = "-".repeat(i % 7);
                let command = format!("job-{i} r{gap}un{token} {padding}");
                entries.push(record(&command, Some("/work"), 0));
                entries.push(record(&command, Some("/work"), 0));
            }
            let mut state = HistoryPickerState::new(entries);
            state.apply_action(HistoryAction::ToggleUnique);
            if incremental {
                state.set_query("run");
                state.select_last();
                state.push_query_text(&token);
                state.push_query_text(" /work");
            } else {
                state.set_query(format!("run{token} /work"));
            }
            assert_eq!((state.match_count(), state.matching_runs()), (72, 144));
            let mut order = Vec::new();
            for _ in (0..state.match_count()).step_by(MAX_RESULTS) {
                order.extend(state.page_indices());
                state.apply_action(HistoryAction::NextPage);
            }
            order
        };
        assert_eq!(ranked(false), ranked(true));
    }

    #[test]
    fn linear_fallback_changes_ranking_not_match_membership() {
        let exact = SkimMatcherV2::default();
        let linear = SkimMatcherV2::default().element_limit(1);
        let choices = [
            "",
            "cargo test",
            "CARGO test",
            "a___b__c",
            "aaabaaaab",
            "目录/项目",
            "İstanbul Straße",
            "编译🙂终端",
            "foo/bar.rs",
            "foo BAR baz",
            " /é/É/ ",
        ];
        let patterns = [
            "",
            "ct",
            "CT",
            "ab",
            "aaaa",
            "目录",
            "目项",
            "🙂端",
            "İS",
            "st",
            "ß",
            "fb",
            "fB",
            " ",
            "éÉ",
            "unmatched",
        ];
        for choice in choices {
            for pattern in patterns {
                assert_eq!(
                    exact.fuzzy_match(choice, pattern).is_some(),
                    linear.fuzzy_match(choice, pattern).is_some(),
                    "choice {choice:?}, pattern {pattern:?}",
                );
            }
        }
    }

    #[test]
    fn long_history_queries_search_full_commands_and_cwd_without_truncation() {
        let command = format!(
            "{} target",
            "a".repeat(MAX_SHARED_HISTORY_COMMAND_BYTES - 7)
        );
        let cwd = format!("/{}目录", "d".repeat(MAX_HISTORY_CWD_BYTES - 7));
        let mut state = HistoryPickerState::new(vec![
            record(&command, Some(&cwd), 0),
            record(&command, Some(&cwd), 1),
            record("unrelated", None, 0),
        ]);
        state.set_query(format!("{} target", "a".repeat(512)));
        assert_eq!(state.match_count(), 2);
        assert_eq!(
            state.filtered()[0].exit_code,
            0,
            "ties retain newest-first order"
        );
        assert_eq!(state.selected_command().as_deref(), Some(command.as_str()));
        state.set_query("target 目录");
        assert_eq!(
            state.match_count(),
            2,
            "a match can cross from command to cwd"
        );
        state.apply_action(HistoryAction::SetStatus(HistoryStatus::Failed));
        assert_eq!(state.match_count(), 1);
        assert_eq!(state.filtered()[0].exit_code, 1);
        state.set_query("TARGET");
        assert_eq!(
            state.match_count(),
            0,
            "smart-case semantics survive fallback"
        );
    }

    #[test]
    fn cwd_participates_in_matching() {
        let mut state = HistoryPickerState::new(vec![
            record("make -j8", Some("/home/u/myproj"), 0),
            record("make -j8", Some("/home/u/other"), 0),
        ]);
        state.set_query("myproj");
        let filtered = state.filtered();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].cwd.as_deref(), Some("/home/u/myproj"));
    }

    #[test]
    fn arrows_reach_every_loaded_record_with_only_one_page_materialized() {
        let entries = (0..PICKER_MAX_ENTRIES)
            .map(|i| record(&format!("command-{i}"), None, 0))
            .collect();
        let mut state = HistoryPickerState::new(entries);
        let rebuilds = state.rebuild_count;
        for i in 0..PICKER_MAX_ENTRIES {
            let page = state.page_range();
            assert!(page.len() <= MAX_RESULTS);
            assert_eq!(page.start + state.page_selection(), i);
            assert_eq!(
                state.filtered()[state.page_selection()].command,
                format!("command-{i}")
            );
            state.select_next();
        }
        assert_eq!(state.selected, 0);
        state.select_prev();
        assert_eq!(state.selected, PICKER_MAX_ENTRIES - 1);
        assert_eq!(state.page_range(), 1995..2000);
        state.select_next();
        assert_eq!(state.selected_command().as_deref(), Some("command-0"));
        assert_eq!(state.rebuild_count, rebuilds);
    }

    #[test]
    fn ranked_pages_match_full_sort_and_keep_original_click_across_edits() {
        let entries = (0..MAX_RESULTS * 2 + 3)
            .map(|i| record(&format!("{}测试-{i}", "a".repeat(i % 4)), None, i as i32))
            .collect();
        let mut state = HistoryPickerState::new(entries);
        state.target_session_id = Some(23);
        state.set_query("测试");
        let rebuilds = state.rebuild_count;
        let mut expected = state.candidates.clone();
        expected.sort_by_key(|hit| hit.rank(false));
        assert!(state.tail_unranked);
        state.apply_action(HistoryAction::NextPage);
        assert!(!state.tail_unranked);
        assert_eq!(state.candidates, expected);
        assert_eq!(state.page_range(), MAX_RESULTS..2 * MAX_RESULTS);
        let clicked = state.page_records().next().unwrap().clone();
        let recall = state.selected_recall().unwrap();
        assert_eq!(recall, (23, clicked.command.clone()));
        state.select_last();
        assert_eq!(state.page_selection(), 2);
        state.apply_action(HistoryAction::NextPage);
        assert_eq!(state.selected, expected.len() - 1);
        state.apply_action(HistoryAction::PreviousPage);
        assert_eq!(state.selected, MAX_RESULTS + 2);
        state.select_first();
        state.apply_action(HistoryAction::PreviousPage);
        assert_eq!(state.selected, 0);
        assert_eq!(state.rebuild_count, rebuilds);
        state.select_last();
        state.set_query("测试-32");
        assert_eq!(state.selected, 0);
        assert_eq!(state.selected_command().unwrap(), "测试-32");
        assert_eq!(
            accept_clicked_record(&mut Some(state), &clicked),
            Some(recall)
        );
    }

    #[test]
    fn paging_resets_on_filters_and_handles_empty_and_exact_pages() {
        let mut state = HistoryPickerState::new(
            (0..2 * MAX_RESULTS)
                .map(|i| record(&format!("command-{i}"), None, (i % 2) as i32))
                .collect(),
        );
        state.apply_action(HistoryAction::NextPage);
        assert_eq!(state.page_range(), MAX_RESULTS..2 * MAX_RESULTS);
        state.apply_action(HistoryAction::SetStatus(HistoryStatus::Failed));
        assert_eq!(state.page_range(), 0..MAX_RESULTS);
        assert_eq!(state.selected_command().unwrap(), "command-1");
        state.set_query("absent");
        state.select_last();
        state.select_next();
        state.select_prev();
        state.apply_action(HistoryAction::NextPage);
        state.apply_action(HistoryAction::PreviousPage);
        assert_eq!(state.page_range(), 0..0);
        assert_eq!(state.selected_command(), None);
    }

    #[test]
    fn directory_and_status_filters_compose_before_the_result_cap() {
        let mut entries: Vec<_> = (0..MAX_RESULTS + 5)
            .map(|i| record(&format!("cargo unrelated-{i}"), Some("/work/other"), 1))
            .collect();
        entries.extend([
            record("cargo test", Some("/work/项目"), 1),
            record("cargo check", Some("/work/项目"), 0),
            record("cargo prefix", Some("/work/项目-old"), 1),
            record("cargo nested", Some("/work/项目/src"), 1),
            record("cargo unknown", None, 1),
        ]);
        let mut state = HistoryPickerState::new(entries);
        state.set_current_directory(Some("/work/项目".into()));
        state.set_query("cargo");
        state.select_next();
        state.apply_action(HistoryAction::ToggleDirectory);
        assert_eq!(state.selected, 0);
        assert_eq!(state.match_count(), 2);
        state.apply_action(HistoryAction::SetStatus(HistoryStatus::Failed));
        assert_eq!(state.match_count(), 1);
        assert_eq!(state.selected_command().as_deref(), Some("cargo test"));
        state.apply_action(HistoryAction::SetStatus(HistoryStatus::Success));
        assert_eq!(state.selected_command().as_deref(), Some("cargo check"));
        state.apply_action(HistoryAction::Reset);
        assert_eq!(state.query(), "");
        assert!(!state.directory_only());
        assert_eq!(state.match_count(), MAX_RESULTS + 10);
        assert_eq!(state.filtered().len(), MAX_RESULTS);
    }

    #[test]
    fn unique_keeps_the_newest_matching_execution_per_command_and_directory() {
        let mut newest_failure = record("cargo test", Some("/work/a"), -9);
        newest_failure.end_time_ms = Some(42);
        let mut state = HistoryPickerState::new(vec![
            record("cargo test", Some("/work/a"), 0),
            newest_failure,
            record("cargo test", Some("/work/a"), 1),
            record("cargo test", Some("/work/b"), 1),
            record("cargo test", None, 1),
            record("cargo test", None, 1),
        ]);
        state.apply_action(HistoryAction::ToggleUnique);
        assert_eq!(state.match_count(), 3);
        assert_eq!(state.filtered()[0].exit_code, 0);
        state.set_query("cargo");
        state.apply_action(HistoryAction::SetStatus(HistoryStatus::Failed));
        assert_eq!(state.match_count(), 3);
        let filtered = state.filtered();
        let local = filtered
            .iter()
            .find(|record| record.cwd.as_deref() == Some("/work/a"))
            .unwrap();
        assert_eq!(local.exit_code, -9);
        assert_eq!(local.end_time_ms, Some(42));
        assert_eq!(
            state.entries.len(),
            6,
            "folding never changes persisted records"
        );
        state.apply_action(HistoryAction::ToggleUnique);
        assert_eq!(state.match_count(), 5);
    }

    #[test]
    fn frequent_groups_only_eligible_runs_and_restores_the_unique_preference() {
        let mut picker = HistoryPickerState::new(vec![
            record("ls", None, 0),
            record("test", Some("/a"), 0),
            record("test", Some("/b"), 2),
            record("test", Some("/a"), 7),
            record("test", Some("/a"), 5),
            record("test", Some("/b"), 4),
        ]);
        let rows = |state: &HistoryPickerState| {
            state
                .page_rows()
                .map(|(row, _, runs)| (row.exit_code, runs))
                .collect::<Vec<_>>()
        };
        assert_eq!(picker.matching_runs(), 6);
        assert!(picker.page_rows().all(|(_, _, runs)| runs == 1));
        picker.apply_action(HistoryAction::ToggleFrequent);
        assert!(picker.frequent() && picker.unique());
        assert_eq!(rows(&picker), [(0, 3), (2, 2), (0, 1)]);
        picker.apply_action(HistoryAction::ToggleFrequent);
        assert!(!picker.frequent() && !picker.unique());
        assert_eq!(picker.match_count(), 6);
        picker.apply_action(HistoryAction::ToggleUnique);
        assert_eq!(rows(&picker), [(0, 1), (0, 3), (2, 2)]);
        picker.apply_action(HistoryAction::ToggleFrequent);
        picker.apply_action(HistoryAction::SetStatus(HistoryStatus::Failed));
        assert_eq!(rows(&picker), [(2, 2), (7, 2)]);
        assert_eq!(picker.matching_runs(), 4);
        picker.set_current_directory(Some("/a".into()));
        picker.apply_action(HistoryAction::ToggleDirectory);
        assert_eq!(rows(&picker), [(7, 2)]);
        assert_eq!(picker.matching_runs(), 2);
        picker.apply_action(HistoryAction::ToggleFrequent);
        assert!(!picker.frequent() && picker.unique());
        picker.apply_action(HistoryAction::ToggleFrequent);
        picker.apply_action(HistoryAction::ToggleUnique);
        assert!(!picker.frequent() && !picker.unique());
        assert_eq!(rows(&picker), [(7, 1), (5, 1)]);
        picker.apply_action(HistoryAction::ToggleFrequent);
        picker.apply_action(HistoryAction::Reset);
        assert!(!picker.frequent() && !picker.unique());
        assert_eq!((picker.match_count(), picker.matching_runs()), (6, 6));
    }

    #[test]
    fn frequent_breaks_ties_by_match_quality_then_recency_and_counts_all_pages() {
        let mut entries = Vec::new();
        for i in 0..=MAX_RESULTS {
            entries.push(record(&format!("git log {i}"), None, 0));
        }
        for (command, count) in [("echo abcgit", 2), ("git", 2), ("echo git", 3)] {
            entries.extend((0..count).map(|_| record(command, None, 0)));
        }
        let mut picker = session_picker(23, entries);
        picker.apply_action(HistoryAction::ToggleFrequent);
        picker.set_query("g");
        picker.set_query("git");
        let top_three = |state: &HistoryPickerState| {
            state
                .page_rows()
                .take(3)
                .map(|(_, preview, _)| preview.text)
                .collect::<Vec<_>>()
        };
        assert_eq!(top_three(&picker), ["echo git", "git", "echo abcgit"]);
        picker.apply_action(HistoryAction::ToggleLiteral);
        assert_eq!(top_three(&picker), ["echo git", "echo abcgit", "git"]);
        assert_eq!(picker.match_count(), MAX_RESULTS + 4);
        assert_eq!(picker.matching_runs(), MAX_RESULTS + 8);
        let rebuilds = picker.rebuild_count;
        picker.apply_action(HistoryAction::NextPage);
        assert_eq!(
            picker.selected_recall(),
            Some((23, format!("git log {}", MAX_RESULTS - 3)))
        );
        picker.select_last();
        assert_eq!(
            picker.selected_command().unwrap(),
            format!("git log {MAX_RESULTS}")
        );
        assert_eq!(picker.rebuild_count, rebuilds);
        assert_eq!(picker.matching_runs(), MAX_RESULTS + 8);
        picker.set_query("git log");
        assert_eq!(picker.page_range().start, 0);
        assert_eq!(picker.matching_runs(), MAX_RESULTS + 1);
        picker.set_query("git log missing");
        assert_eq!(picker.matching_runs(), 0);
        picker.set_query("git");
        assert_eq!(picker.matching_runs(), MAX_RESULTS + 8);
        assert_eq!(picker.selected_command().as_deref(), Some("echo git"));
    }

    #[test]
    fn missing_or_unsafe_directory_cannot_enable_a_directory_filter() {
        let mut state = HistoryPickerState::new(vec![
            record("local", Some("/work/a"), 0),
            record("other", Some("/work/b"), 1),
        ]);
        for cwd in [
            None,
            Some("relative"),
            Some("/work/\u{202e}spoof"),
            Some("/work/\u{fffd}"),
            Some("/work/\n"),
        ] {
            state.set_current_directory(cwd.map(str::to_string));
            state.apply_action(HistoryAction::ToggleDirectory);
            assert!(!state.directory_only());
            assert_eq!(state.match_count(), 2);
        }
        state.set_current_directory(Some("/work/a".into()));
        state.apply_action(HistoryAction::ToggleDirectory);
        assert_eq!(state.selected_command().as_deref(), Some("local"));
        state.set_current_directory(Some("/work/b".into()));
        assert_eq!(state.selected_command().as_deref(), Some("other"));
        state.set_current_directory(None);
        assert!(!state.directory_only());
        assert_eq!(state.match_count(), 2);
    }

    #[test]
    fn cached_matches_are_reused_for_render_navigation_and_rejected_queries() {
        let mut state = HistoryPickerState::new(vec![
            record("cargo test", Some("/work/a"), 0),
            record("cargo check", Some("/work/a"), 1),
        ]);
        state.set_query("cargo");
        let rebuilds = state.rebuild_count;
        for _ in 0..20 {
            assert_eq!(state.filtered().len(), 2);
            state.select_next();
            state.select_prev();
            assert_eq!(state.selected_command().as_deref(), Some("cargo test"));
        }
        state.set_query("cargo");
        state.set_query("unsafe\u{202e}query");
        assert_eq!(state.rebuild_count, rebuilds);
        assert_eq!(state.query(), "cargo");
        assert!(state.backspace());
        assert_eq!(state.rebuild_count, rebuilds + 1);
        state.apply_action(HistoryAction::SetStatus(HistoryStatus::Failed));
        assert_eq!(state.rebuild_count, rebuilds + 2);
        assert_eq!(state.selected_command().as_deref(), Some("cargo check"));
        state.set_query("does not match");
        assert_eq!(state.match_count(), 0);
        state.select_prev();
        state.select_next();
        assert_eq!(state.selected_command(), None);
        assert_eq!(state.selected, 0);
    }

    #[test]
    fn load_reads_a_bounded_newest_first_slice() {
        let root =
            std::env::temp_dir().join(format!("frost-history-picker-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).expect("create private history fixture directory");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))
                .expect("make history fixture directory private");
        }
        let path = root.join("history.jsonl");
        let mut contents = String::new();
        for i in 0..PICKER_MAX_ENTRIES + 10 {
            contents.push_str(&format!("{{\"command\":\"cmd-{i}\",\"exit_code\":0}}\n"));
        }
        write_private(&path, contents);

        let state = HistoryPickerState::load(&path);
        std::fs::remove_dir_all(&root).expect("remove history fixture");

        assert_eq!(state.entries.len(), PICKER_MAX_ENTRIES);
        assert!(state.older_not_loaded());
        assert_eq!(
            state.entries.first().map(|r| r.command.as_str()),
            Some(format!("cmd-{}", PICKER_MAX_ENTRIES + 9).as_str())
        );
    }

    #[test]
    fn disk_snapshot_groups_missing_and_blank_directories_as_unknown() {
        let root = std::env::temp_dir().join(format!("frost-history-cwd-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = root.join("history.jsonl");
        write_private(
            &path,
            r#"{"command":"ls","exit_code":1}
{"command":"ls","cwd":null,"exit_code":2}
{"command":"ls","cwd":"","exit_code":3}
{"command":"ls","cwd":"   ","exit_code":4}
{"command":"ls","cwd":"/work","exit_code":5}
{"command":"ls","cwd":"/work ","exit_code":6}
"#,
        );
        let mut state = HistoryPickerState::load(&path);
        std::fs::remove_dir_all(root).unwrap();
        assert!(state.entries[2..].iter().all(|row| row.cwd.is_none()));
        state.set_query("@cwd:unknown -@count:1");
        assert_eq!(state.match_count(), 4);
        state.apply_action(HistoryAction::ToggleUnique);
        let rows = copied_page(&mut state);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["runs"], 4);
        assert_eq!(rows[0]["exit_code"], 4);
        assert_eq!(rows[0]["cwd"], serde_json::Value::Null);
        state.set_query("-@cwd:unknown");
        let rows = copied_page(&mut state);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["cwd"], "/work ");
        assert_eq!(rows[1]["cwd"], "/work");
    }

    #[test]
    fn disk_snapshot_preserves_duplicate_executions_for_status_and_directory_filters() {
        let root =
            std::env::temp_dir().join(format!("frost-history-duplicates-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = root.join("history.jsonl");
        let records = [
            record("cargo test", Some("/work/a"), 1),
            record("cargo test", Some("/work/b"), 1),
            record("cargo test", Some("/work/a"), 0),
        ];
        let mut contents = String::from("corrupt record\n");
        for record in records {
            contents.push_str(&serde_json::to_string(&record).unwrap());
            contents.push('\n');
        }
        contents.push_str("{\"command\":\"incomplete append\",\"exit_code\":0}");
        write_private(&path, contents);
        let mut state = HistoryPickerState::load(&path);
        assert_eq!(state.entry_count(), 3);
        assert!(!state.older_not_loaded());
        state.apply_action(HistoryAction::ToggleUnique);
        assert_eq!(state.match_count(), 2);
        state.set_current_directory(Some("/work/a".into()));
        state.apply_action(HistoryAction::ToggleDirectory);
        state.apply_action(HistoryAction::SetStatus(HistoryStatus::Failed));
        assert_eq!(state.match_count(), 1);
        assert_eq!(
            state.filtered()[0].exit_code,
            1,
            "a later success must not erase this failure"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tail_reader_omits_fragments_and_reports_a_truncated_history() {
        let root =
            std::env::temp_dir().join(format!("frost-history-tail-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("history.jsonl");
        write_private(&path, b"first\nsecond\nthird\nincomplete");
        let (tail, truncated) = crate::persistence::read_jsonl_tail(&path, 16).unwrap();
        assert_eq!(tail, b"third\n");
        assert!(truncated);
        let (tail, truncated) = crate::persistence::read_jsonl_tail(&path, 23).unwrap();
        assert_eq!(tail, b"second\nthird\n");
        assert!(
            truncated,
            "a newline just before the window keeps the first whole record"
        );
        let (tail, truncated) = crate::persistence::read_jsonl_tail(&path, 100).unwrap();
        assert_eq!(tail, b"first\nsecond\nthird\n");
        assert!(!truncated);
        assert!(crate::persistence::read_jsonl_tail(&path, 0)
            .unwrap()
            .0
            .is_empty());

        write_private(
            &path,
            format!(
                "{}\n{{\"command\":\"latest\",\"exit_code\":1}}\n",
                "x".repeat(PICKER_TAIL_BYTES as usize)
            ),
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let state = HistoryPickerState::load(&path);
        assert_eq!(state.entry_count(), 1);
        assert_eq!(state.selected_command().as_deref(), Some("latest"));
        assert!(state.older_not_loaded());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn load_of_a_missing_file_yields_an_empty_picker() {
        let root = std::env::temp_dir().join(format!(
            "frost-history-picker-missing-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&root).expect("create private history fixture directory");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))
                .expect("make history fixture directory private");
        }
        let path = root.join("history.jsonl");
        let state = HistoryPickerState::load(&path);
        std::fs::remove_dir_all(&root).expect("remove history fixture");
        assert!(state.filtered().is_empty());
        assert_eq!(state.selected_command(), None);
    }

    #[test]
    fn query_drops_controls_and_truncates_on_a_char_boundary() {
        let mut state = HistoryPickerState::new(vec![record("cargo test", None, 0)]);
        state.selected = 3;
        assert!(state.push_query_text("ca\nrg\u{1b}o"));
        assert_eq!(state.query, "cargo");
        assert_eq!(state.selected, 0);
        assert!(!state.push_query_text("\n"));
        assert_eq!(state.query, "cargo");

        state.set_query(format!("{}x", "界".repeat(MAX_HISTORY_QUERY_BYTES)));
        assert!(state.query.len() <= MAX_HISTORY_QUERY_BYTES);
        assert!(state.query.is_char_boundary(state.query.len()));
        assert!(!state.query.contains('x'));
        assert_eq!(state.query.chars().next(), Some('界'));

        state.set_query(format!("{}y", "x".repeat(MAX_HISTORY_QUERY_BYTES)));
        assert_eq!(state.query.len(), MAX_HISTORY_QUERY_BYTES);
        assert!(!state.query.contains('y'));
        let filled = state.query.clone();
        assert!(!state.push_query_text("z"));
        assert_eq!(state.query, filled);

        assert!(state.backspace());
        assert_eq!(state.query.len(), filled.len() - 1);
        state.set_query("cargo");
        state.set_query("cargo\u{202e}test");
        assert_eq!(state.query, "cargo");
        assert!(!state.query.contains('\u{202e}'));
        assert!(!state.query.contains('\u{fffd}'));
        assert!(!state.filtered().is_empty());
        state.set_query("cargo\u{fffd}test");
        assert_eq!(state.query, "cargo");
        assert_eq!(state.selected_command(), Some("cargo test".into()));
    }
}
