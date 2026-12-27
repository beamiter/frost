//! Pure logic for Warp-style command blocks (anvil/forge design contract):
//! outcome classification, badge text, row-span math, and badge fitting.
//! Everything here is renderer-agnostic so it can be unit tested; the paint
//! code in `terminal_view` and the per-frame builder in `main` stay thin.

use std::collections::HashSet;
use std::ops::Range;

pub(crate) use crate::review_text::{
    line_is_unsafe as command_text_is_unsafe, output_is_unsafe as clipboard_multiline_is_unsafe,
};

// Keep Frost's established paths while making jterm_core the sole owner of
// lifecycle semantics and stable vocabulary. These free functions remain as
// small serializer adapters around the shared inherent methods.
pub use jterm_core::block_contract::{
    assess_lifecycle, BlockLifecycleHealth, CompletionProvenance,
};

pub const fn completion_provenance_schema_name(value: CompletionProvenance) -> &'static str {
    value.schema_name()
}

pub const fn lifecycle_health_schema_name(value: BlockLifecycleHealth) -> &'static str {
    value.schema_name()
}

pub const fn lifecycle_badge_suffix(
    start_mark_seen: bool,
    provenance: CompletionProvenance,
) -> Option<&'static str> {
    match (assess_lifecycle(start_mark_seen, provenance), provenance) {
        (BlockLifecycleHealth::Healthy, _) => None,
        (BlockLifecycleHealth::Recovered, _) => Some("recovered"),
        (BlockLifecycleHealth::Degraded, CompletionProvenance::BoundaryInferred) => {
            Some("inferred")
        }
        (BlockLifecycleHealth::Degraded, _) => Some("degraded"),
        (BlockLifecycleHealth::Incomplete, _) => Some("incomplete"),
    }
}

pub const fn lifecycle_detail(
    start_mark_seen: bool,
    provenance: CompletionProvenance,
) -> &'static str {
    match (start_mark_seen, provenance) {
        (true, CompletionProvenance::ShellReported) => {
            "Completion confirmed by matching OSC 133 start/end marks"
        }
        (_, CompletionProvenance::JournalRecovered) => {
            "Completion recovered from the execution journal"
        }
        (_, CompletionProvenance::BoundaryInferred) => {
            "Completion inferred at the next shell boundary; exit status is unknown"
        }
        (false, CompletionProvenance::ShellReported) => {
            "Shell end mark observed without a matching command-start mark"
        }
        (_, CompletionProvenance::Unknown) => "Command lifecycle is incomplete",
    }
}

/// Pane-local bookmarks for retained command blocks.
///
/// Bookmarks key on stable zone ids, just like [`BlockSelection`], but carry
/// no active edge or range semantics. The terminal owns a bounded zone deque,
/// so callers reconcile this set against its oldest-first live id list before
/// displaying or acting on bookmarks. [`Self::neighbor`] performs that
/// reconciliation itself so a stale id can never become a navigation target.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlockBookmarks {
    bookmarked: HashSet<u64>,
}

impl BlockBookmarks {
    pub fn contains(&self, id: u64) -> bool {
        self.bookmarked.contains(&id)
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.bookmarked.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bookmarked.is_empty()
    }

    /// Toggle one stable zone id and return whether it is bookmarked now.
    pub fn toggle(&mut self, id: u64) -> bool {
        if self.bookmarked.remove(&id) {
            false
        } else {
            self.bookmarked.insert(id);
            true
        }
    }

    pub fn clear(&mut self) {
        self.bookmarked.clear();
    }

    /// Drop ids no longer retained by the terminal and report whether any
    /// live bookmarks remain.
    pub fn retain(&mut self, ids: &[u64]) -> bool {
        self.bookmarked.retain(|id| ids.contains(id));
        !self.bookmarked.is_empty()
    }

    /// Find the nearest bookmarked block strictly older/newer than `current`,
    /// wrapping to the opposite edge. `ids` is terminal order, oldest first.
    /// With no live current id, navigation enters at the requested edge:
    /// newest for `older`, oldest for newer. A sole bookmark therefore wraps
    /// to itself. Stale bookmark ids are removed before searching.
    pub fn neighbor(&mut self, ids: &[u64], current: Option<u64>, older: bool) -> Option<u64> {
        if !self.retain(ids) {
            return None;
        }

        let oldest = || {
            ids.iter()
                .find(|&&id| self.bookmarked.contains(&id))
                .copied()
        };
        let newest = || {
            ids.iter()
                .rev()
                .find(|&&id| self.bookmarked.contains(&id))
                .copied()
        };
        let position = current.and_then(|id| ids.iter().position(|&live| live == id));
        if older {
            position
                .and_then(|position| {
                    ids[..position]
                        .iter()
                        .rev()
                        .find(|&&id| self.bookmarked.contains(&id))
                        .copied()
                })
                .or_else(newest)
        } else {
            position
                .and_then(|position| {
                    ids[position + 1..]
                        .iter()
                        .find(|&&id| self.bookmarked.contains(&id))
                        .copied()
                })
                .or_else(oldest)
        }
    }
}

/// Pane-local Warp-style finished-block selection.
///
/// `active` is the moving edge used by keyboard navigation and `anchor` is
/// the fixed edge used by Shift+click / Shift+Up/Down. Keeping the set here,
/// rather than as three loosely-related fields on the UI session, makes every
/// transition preserve the same invariants: active/anchor always name a
/// selected block, and an empty set has neither.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlockSelection {
    selected: HashSet<u64>,
    active: Option<u64>,
    anchor: Option<u64>,
}

impl BlockSelection {
    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    /// Number of retained blocks in the current selection.
    ///
    /// Navigation needs this independently of the active edge: moving newer
    /// from a multi-block range at the newest edge first contracts the range
    /// to that one block, and only the following step exits selection mode.
    pub fn len(&self) -> usize {
        self.selected.len()
    }

    pub fn contains(&self, id: u64) -> bool {
        self.selected.contains(&id)
    }

    pub fn active(&self) -> Option<u64> {
        self.active
    }

    pub fn clear(&mut self) {
        self.selected.clear();
        self.active = None;
        self.anchor = None;
    }

    /// Replace the selection with one active block (or clear it).
    pub fn replace(&mut self, id: Option<u64>) {
        self.clear();
        if let Some(id) = id {
            self.selected.insert(id);
            self.active = Some(id);
            self.anchor = Some(id);
        }
    }

    /// Select the entire oldest-first block list. The newest block is the
    /// active edge and the oldest is the fixed range anchor, matching
    /// anvil/forge.
    pub fn select_all(&mut self, ids: &[u64]) {
        self.clear();
        let (Some(&first), Some(&last)) = (ids.first(), ids.last()) else {
            return;
        };
        self.selected.extend(ids.iter().copied());
        self.anchor = Some(first);
        self.active = Some(last);
    }

    /// Apply the family card-click contract. Plain (including Ctrl-only on a
    /// header) replaces, Shift selects the inclusive range from the fixed
    /// anchor, and Ctrl+Shift toggles one block.
    pub fn click(&mut self, ids: &[u64], target: u64, ctrl: bool, shift: bool) {
        if ctrl && shift {
            self.toggle(ids, target);
        } else if shift {
            let anchor = self.anchor.or(self.active).unwrap_or(target);
            self.select_range(ids, anchor, target);
        } else {
            self.replace(Some(target));
        }
    }

    /// Make a context-clicked block the active/anchor edge without collapsing
    /// a multi-selection that already contains it.
    pub fn activate(&mut self, ids: &[u64], target: u64) {
        self.retain(ids);
        if !self.selected.contains(&target) {
            self.replace(Some(target));
            return;
        }
        self.active = Some(target);
        self.anchor = Some(target);
    }

    /// Extend/contract the active edge by one item while retaining the fixed
    /// anchor. Returns the new active id, or `None` at the requested edge.
    pub fn extend_step(&mut self, ids: &[u64], older: bool) -> Option<u64> {
        let active = self.active?;
        let position = ids.iter().position(|&id| id == active)?;
        let target_index = if older {
            position.checked_sub(1)?
        } else if position + 1 < ids.len() {
            position + 1
        } else {
            return None;
        };
        let target = ids[target_index];
        let anchor = self.anchor.unwrap_or(active);
        self.select_range(ids, anchor, target);
        Some(target)
    }

    /// Remove ids no longer retained by the terminal's bounded zone history
    /// and report whether a live selection remains.
    pub fn retain(&mut self, ids: &[u64]) -> bool {
        self.selected.retain(|id| ids.contains(id));
        if self.selected.is_empty() {
            self.clear();
            return false;
        }
        if self.active.is_none_or(|id| !self.selected.contains(&id)) {
            self.active = ids
                .iter()
                .rev()
                .find(|&&id| self.selected.contains(&id))
                .copied();
        }
        if self.anchor.is_none_or(|id| !self.selected.contains(&id)) {
            self.anchor = self.active;
        }
        true
    }

    fn select_range(&mut self, ids: &[u64], anchor: u64, target: u64) {
        let Some(anchor_index) = ids.iter().position(|&id| id == anchor) else {
            self.replace(Some(target));
            return;
        };
        let Some(target_index) = ids.iter().position(|&id| id == target) else {
            self.replace(Some(target));
            return;
        };
        let (start, end) = if anchor_index <= target_index {
            (anchor_index, target_index)
        } else {
            (target_index, anchor_index)
        };
        self.selected.clear();
        self.selected.extend(ids[start..=end].iter().copied());
        self.active = Some(target);
        self.anchor = Some(anchor);
    }

    fn toggle(&mut self, ids: &[u64], target: u64) {
        if self.selected.remove(&target) {
            if self.selected.is_empty() {
                self.clear();
                return;
            }
            if self.active == Some(target)
                || self
                    .active
                    .is_none_or(|id| !self.selected.contains(&id) || !ids.contains(&id))
            {
                self.active = ids
                    .iter()
                    .rev()
                    .find(|&&id| self.selected.contains(&id))
                    .copied();
                // A stale-only remainder is not a usable selection. Preserve
                // the type invariant instead of leaving an invisible non-empty
                // set that still owns keyboard input.
                if self.active.is_none() {
                    self.clear();
                    return;
                }
            }
            if self.anchor == Some(target)
                || self
                    .anchor
                    .is_none_or(|id| !self.selected.contains(&id) || !ids.contains(&id))
            {
                self.anchor = self.active;
            }
        } else {
            self.selected.insert(target);
            self.active = Some(target);
            self.anchor = Some(target);
        }
    }
}

/// Why a multi-block command reinput could not be built atomically.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedCommandsError {
    Empty,
    Truncated,
    TooLarge,
    Unsafe,
}

/// Sanitization-ready selected command text plus the number of command-bearing
/// blocks that contributed to it. The count deliberately excludes selected
/// background/blank blocks so success UI describes what will actually be
/// inserted rather than the size of the visual selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedCommands {
    pub text: String,
    pub block_count: usize,
}

/// Collect selected commands in terminal order. Background blocks are
/// skipped. A shell-truncated command or aggregate beyond `max_bytes` rejects
/// the whole operation: returning a partial command set could have different
/// shell semantics from what the user reviewed.
pub fn selected_commands<'a, I>(
    zones: I,
    selection: &BlockSelection,
    max_bytes: usize,
) -> Result<SelectedCommands, SelectedCommandsError>
where
    I: IntoIterator<Item = (u64, Option<&'a str>, bool)>,
{
    let mut output = String::new();
    let mut block_count = 0usize;
    let mut retained_count = 0usize;
    for (id, command, truncated) in zones {
        if !selection.contains(id) {
            continue;
        }
        retained_count += 1;
        // Missing text is background only when metadata says it is complete.
        // Reject an incomplete selected member before skipping empty text.
        if truncated {
            return Err(SelectedCommandsError::Truncated);
        }
        let Some(command) = command.filter(|command| !command.trim().is_empty()) else {
            continue;
        };
        if command_text_is_unsafe(command) {
            return Err(SelectedCommandsError::Unsafe);
        }
        let separator = usize::from(!output.is_empty());
        let Some(next_len) = output
            .len()
            .checked_add(separator)
            .and_then(|length| length.checked_add(command.len()))
        else {
            return Err(SelectedCommandsError::TooLarge);
        };
        if next_len > max_bytes {
            return Err(SelectedCommandsError::TooLarge);
        }
        if separator != 0 {
            output.push('\n');
        }
        output.push_str(command);
        block_count += 1;
    }
    if retained_count != selection.len() {
        Err(SelectedCommandsError::Truncated)
    } else if output.is_empty() {
        Err(SelectedCommandsError::Empty)
    } else {
        Ok(SelectedCommands {
            text: output,
            block_count,
        })
    }
}

/// How a completed command block ended. `Unknown` is deliberately distinct
/// from `Success`: an OSC 133 `D` without an exit code reports *nothing*, and
/// rendering it as a green check would be a success this terminal never
/// observed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockOutcome {
    /// No command at all (empty prompt line, or output with no command).
    Background,
    Success,
    Failed(i32),
    Unknown,
}

/// Classify a completed zone. Background (no/blank command) trumps the exit
/// code; otherwise only an explicit `Some(0)` may read as success.
pub fn classify(command: Option<&str>, exit_code: Option<i32>) -> BlockOutcome {
    use jterm_core::block_contract::CompletedBlockOutcome;

    match jterm_core::block_contract::classify_completed(command, exit_code) {
        CompletedBlockOutcome::Background => BlockOutcome::Background,
        CompletedBlockOutcome::Success => BlockOutcome::Success,
        CompletedBlockOutcome::Failed(code) => BlockOutcome::Failed(code),
        CompletedBlockOutcome::Unknown => BlockOutcome::Unknown,
    }
}

pub(crate) fn eva_failure_zone(zone: &crate::terminal::CommandZone) -> bool {
    !zone.rows_evicted
        && zone.command_exact
        && !zone.command_truncated
        && assess_lifecycle(zone.start_mark_seen, zone.completion_provenance)
            == BlockLifecycleHealth::Healthy
        && matches!(
            classify(zone.command.as_deref(), zone.exit_code),
            BlockOutcome::Failed(_)
        )
}

/// Human duration for the block badge (family contract, same as forge).
/// Minute-plus durations keep their seconds ("1m32s") — a bare "2m" can't
/// distinguish a 61s build from a 179s one, which is exactly the range users
/// compare across runs.
pub fn format_duration(dur_ms: u64) -> String {
    if dur_ms < 1000 {
        format!("{dur_ms}ms")
    } else if dur_ms < 60_000 {
        format!("{:.1}s", dur_ms as f64 / 1000.0)
    } else if dur_ms < 3_600_000 {
        let m = dur_ms / 60_000;
        let s = (dur_ms % 60_000) / 1000;
        if s == 0 {
            format!("{m}m")
        } else {
            format!("{m}m{s:02}s")
        }
    } else {
        let h = dur_ms / 3_600_000;
        let m = (dur_ms % 3_600_000) / 60_000;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h{m:02}m")
        }
    }
}

/// First-row card badge text (running blocks have their own live badge).
/// Background output and unknown completions stay explicit rather than looking
/// like ordinary successful commands.
/// Failed blocks name the killing signal right after the code (the
/// `jterm_core::bottom_bar` convention), with the duration last.
pub fn badge_text(outcome: BlockOutcome, duration_ms: Option<u64>) -> Option<String> {
    match outcome {
        BlockOutcome::Background => Some("↻ Background".to_string()),
        BlockOutcome::Success => Some(match duration_ms {
            Some(ms) => format!("✓ {}", format_duration(ms)),
            None => "✓".to_string(),
        }),
        BlockOutcome::Failed(code) => {
            let mut text = format!("✗ exit:{code}");
            if let Some(signal) = jterm_core::exit_status::signal_name_for_exit(code) {
                text.push_str(&format!(" {signal}"));
            }
            if let Some(ms) = duration_ms {
                text.push_str(&format!(" · {}", format_duration(ms)));
            }
            Some(text)
        }
        BlockOutcome::Unknown => Some("? exit:?".to_string()),
    }
}

/// Final badge plus a compact lifecycle qualifier. Background output has no
/// command start/end lifecycle, so its existing badge remains unchanged.
pub fn badge_text_with_lifecycle(
    outcome: BlockOutcome,
    duration_ms: Option<u64>,
    start_mark_seen: bool,
    provenance: CompletionProvenance,
) -> Option<String> {
    let mut text = badge_text(outcome, duration_ms)?;
    if !matches!(outcome, BlockOutcome::Background) {
        if let Some(suffix) = lifecycle_badge_suffix(start_mark_seen, provenance) {
            text.push_str(" · ");
            text.push_str(suffix);
        }
    }
    Some(text)
}

/// What toggling collapse should do for the currently selected block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollapseToggle {
    /// No block is selected, so a chord has no target to fold.
    NoSelection,
    /// The block is folded; unfold it.
    Expand,
    /// The block is unfolded and still owns retained output rows; fold it.
    Collapse,
    /// Unfolded, but its output rows are gone — folding would hide nothing
    /// and would leave a summary row standing in for content that no longer
    /// exists.
    NoRetainedOutput,
}

/// Decide a collapse toggle from the selection and the block's current state.
///
/// Deliberately selection-driven: the context menu folds the block under the
/// pointer, but a keyboard chord has no pointer, and reusing the copy verbs'
/// "newest block" fallback would let a stray keypress fold output the user is
/// reading.
pub fn collapse_toggle(
    selected: Option<u64>,
    collapsed: bool,
    has_retained_output: bool,
) -> CollapseToggle {
    if selected.is_none() {
        return CollapseToggle::NoSelection;
    }
    if collapsed {
        // Always recoverable, even when stale provenance made the fold
        // ineffective — otherwise the state could not be undone.
        return CollapseToggle::Expand;
    }
    if has_retained_output {
        CollapseToggle::Collapse
    } else {
        CollapseToggle::NoRetainedOutput
    }
}

/// Appended to a shortened badge whose block did not complete cleanly.
///
/// The shortening ladder drops the spelled-out `inferred` / `degraded` /
/// `recovered` qualifier long before it drops the outcome glyph, so this
/// one-character mark carries the warning the words would have. Without it a
/// boundary-inferred completion would render exactly like a shell-reported
/// one, which is the provenance confusion the block contract exists to avoid.
pub const LIFECYCLE_SHORT_MARK: char = '~';

const fn badge_glyph(outcome: BlockOutcome) -> &'static str {
    match outcome {
        BlockOutcome::Success => "✓",
        BlockOutcome::Failed(_) => "✗",
        BlockOutcome::Unknown => "?",
        BlockOutcome::Background => "↻",
    }
}

/// Progressively shorter renderings of one finished block's badge, longest
/// first.
///
/// A badge is painted only over a row's blank tail, so a long command line
/// leaves little room. Offering a single length meant the badge was dropped
/// outright when it did not fit — and since failure badges are the longest
/// (exit code, signal, duration, lifecycle qualifier), the outcome vanished
/// from exactly the blocks worth triaging. Every rung still starts with the
/// outcome glyph, so no shortened form can read as a different outcome, and a
/// non-healthy lifecycle keeps [`LIFECYCLE_SHORT_MARK`].
///
/// Lazily produced: this runs per zone per frame up to the 256-zone cap, and
/// the first rung normally fits, so the shorter forms are never built.
pub fn badge_ladder(
    outcome: BlockOutcome,
    duration_ms: Option<u64>,
    start_mark_seen: bool,
    provenance: CompletionProvenance,
    clock: Option<String>,
) -> BadgeLadder {
    BadgeLadder {
        outcome,
        duration_ms,
        start_mark_seen,
        provenance,
        clock,
        step: 0,
        last: None,
    }
}

/// Iterator returned by [`badge_ladder`].
pub struct BadgeLadder {
    outcome: BlockOutcome,
    duration_ms: Option<u64>,
    start_mark_seen: bool,
    provenance: CompletionProvenance,
    clock: Option<String>,
    step: u8,
    last: Option<String>,
}

impl BadgeLadder {
    /// Background output has no command lifecycle, so it never carries the
    /// short mark — matching [`badge_text_with_lifecycle`].
    fn short_mark(&self) -> Option<char> {
        (!matches!(self.outcome, BlockOutcome::Background)
            && lifecycle_badge_suffix(self.start_mark_seen, self.provenance).is_some())
        .then_some(LIFECYCLE_SHORT_MARK)
    }

    fn marked(&self, mut text: String) -> String {
        if let Some(mark) = self.short_mark() {
            text.push(mark);
        }
        text
    }

    fn rung(&self, step: u8) -> Option<String> {
        match step {
            // Full text plus the selected block's local finish time.
            0 => {
                let clock = self.clock.as_deref()?;
                let full = badge_text_with_lifecycle(
                    self.outcome,
                    self.duration_ms,
                    self.start_mark_seen,
                    self.provenance,
                )?;
                Some(format!("{full} · {clock}"))
            }
            1 => badge_text_with_lifecycle(
                self.outcome,
                self.duration_ms,
                self.start_mark_seen,
                self.provenance,
            ),
            // Spell out less of the lifecycle, keep the mark and the duration.
            2 => badge_text(self.outcome, self.duration_ms).map(|text| self.marked(text)),
            // Drop the duration; the Slow filter and the menu still carry it.
            3 => badge_text(self.outcome, None).map(|text| self.marked(text)),
            // Failure core: glyph and exit code, without the signal name.
            4 => match self.outcome {
                BlockOutcome::Failed(code) => Some(self.marked(format!("✗ exit:{code}"))),
                _ => None,
            },
            5 => Some(self.marked(badge_glyph(self.outcome).to_string())),
            _ => None,
        }
    }
}

impl Iterator for BadgeLadder {
    type Item = String;

    fn next(&mut self) -> Option<String> {
        loop {
            let step = self.step;
            if step > 5 {
                return None;
            }
            self.step = step.saturating_add(1);
            // Rungs collapse onto each other for short outcomes (a healthy
            // success with no duration is the same string three times over);
            // emitting a repeat would only re-run an identical fit test.
            let Some(text) = self.rung(step) else {
                continue;
            };
            if self.last.as_deref() == Some(text.as_str()) {
                continue;
            }
            self.last = Some(text.clone());
            return Some(text);
        }
    }
}

/// Compact live badge for an OSC 133 command whose `C` arrived but whose
/// `D` has not. Forge keeps an elapsed running header visible while a command
/// executes; frost uses the same feedback in the command's prompt row, where
/// space is much tighter. The arrow is deliberately distinct from the final
/// success/failure glyphs so an in-flight command can never look completed.
pub fn running_badge_text(elapsed_ms: u64) -> String {
    format!("▶ {}", format_duration(elapsed_ms))
}

/// Row span (start inclusive, end exclusive, absolute buffer rows) of each
/// completed block, oldest first. Block `i` runs from its own prompt row to
/// the next block's prompt row; the newest block is closed by
/// `live_boundary` — the in-flight OSC 133 state's prompt row when one
/// exists, otherwise the end of the buffer.
pub fn spans(starts: &[usize], live_boundary: usize) -> Vec<(usize, usize)> {
    starts
        .iter()
        .enumerate()
        .map(|(i, &start)| {
            let end = starts.get(i + 1).copied().unwrap_or(live_boundary);
            (start, end.max(start))
        })
        .collect()
}

/// End-exclusive header hit column for one physical row of a finished card.
/// `usize::MAX` means the full row. Command-bearing cards own every prompt /
/// wrapped-command row before output begins, plus only the command-side cells
/// when output starts on the same row. Background cards have no command span,
/// so their first row remains the synthetic header target.
pub fn finished_header_end_col(
    has_command: bool,
    prompt_start: usize,
    output_start: Option<usize>,
    output_start_col: usize,
    row: usize,
) -> usize {
    if !has_command {
        return if row == prompt_start { usize::MAX } else { 0 };
    }
    match output_start {
        None => usize::MAX,
        Some(output_row) if row < output_row => usize::MAX,
        Some(output_row) if row == output_row => output_start_col,
        Some(_) => 0,
    }
}

/// Family minimum for the live input/running-command surface. Frost maps this
/// to paint metadata only; it never inserts terminal rows or resizes the PTY.
pub const MIN_INPUT_ROWS: usize = 6;

/// Visible slice of the live input/running card in absolute buffer rows.
/// `real_top`/`real_bottom` say whether the corresponding target edge is
/// actually visible, rather than manufactured by viewport clipping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
pub struct VisibleActiveSpan {
    pub start: usize,
    pub end: usize,
    pub real_top: bool,
    pub real_bottom: bool,
}

/// Project the family-sized live card into one viewport. Its target end grows
/// with output/cursor movement but stays at least [`MIN_INPUT_ROWS`] below the
/// prompt. The terminal/grid end remains a hard limit because this is visual
/// chrome over Frost's existing continuous grid.
#[cfg(test)]
pub fn visible_active_span(
    active_start: usize,
    cursor_absolute_row: usize,
    terminal_end: usize,
    viewport_start: usize,
    viewport_end: usize,
) -> Option<VisibleActiveSpan> {
    let target_end = active_start
        .saturating_add(MIN_INPUT_ROWS)
        .max(cursor_absolute_row.saturating_add(1))
        .min(terminal_end);
    let start = active_start.max(viewport_start);
    let end = target_end.min(viewport_end);
    (start < end).then_some(VisibleActiveSpan {
        start,
        end,
        real_top: start == active_start,
        real_bottom: end == target_end,
    })
}

/// Fence for one Markdown code block: `max(3, longest consecutive-backtick
/// run in the body + 1)` backticks (anvil's `markdown_fence` rule), so a body
/// containing ``` still round-trips as a single fenced block.
pub fn markdown_fence(body: &str) -> String {
    let mut longest = 0usize;
    let mut current = 0usize;
    for ch in body.chars() {
        if ch == '`' {
            current += 1;
            longest = longest.max(current);
        } else {
            current = 0;
        }
    }
    "`".repeat(longest.saturating_add(1).max(3))
}

/// One fenced code section (ember's `fenced`, byte-identical): per-body
/// fence, body normalized to exactly one trailing newline before the closing
/// fence (no doubling), and an empty body collapsing to an empty fence pair
/// (`{fence}\n{fence}`) rather than fencing a spurious blank line.
fn fenced(body: &str) -> String {
    let fence = markdown_fence(body);
    let body = body.strip_suffix('\n').unwrap_or(body);
    if body.is_empty() {
        format!("{fence}\n{fence}")
    } else {
        format!("{fence}\n{body}\n{fence}")
    }
}

/// Render untrusted single-line metadata as an inert Markdown code span.
/// OSC-provided cwd values may contain link/image/HTML syntax; a delimiter
/// longer than every backtick run keeps that syntax data-only. Visual-spoof
/// controls are omitted entirely so exported review text cannot reorder or
/// hide the path around it.
fn markdown_meta_code(value: &str) -> String {
    if jterm_core::review_input::contains_visual_spoofing(value) {
        return "`[unsafe path omitted]`".to_string();
    }
    let mut longest = 0usize;
    let mut current = 0usize;
    for character in value.chars() {
        if character == '`' {
            current += 1;
            longest = longest.max(current);
        } else {
            current = 0;
        }
    }
    let fence = "`".repeat(longest.saturating_add(1).max(1));
    if longest > 0 || value.starts_with(' ') || value.ends_with(' ') {
        format!("{fence} {value} {fence}")
    } else {
        format!("{fence}{value}{fence}")
    }
}

/// Text copied for a whole block (anvil's `block_clipboard_text` family
/// rule): command, newline, output — but a blank/absent output copies the
/// bare command with NO trailing newline, and a background block (no
/// command) copies its output alone. Both blank/absent → `None`, so the
/// caller can toast "Block is empty" instead of writing an empty clipboard.
pub fn block_copy_text(command: Option<&str>, output: Option<&str>) -> Option<String> {
    let command = command.filter(|command| !command.trim().is_empty());
    let output = output.filter(|output| !output.trim().is_empty());
    match (command, output) {
        (Some(command), Some(output)) => Some(format!("{command}\n{output}")),
        (Some(command), None) => Some(command.to_string()),
        (None, Some(output)) => Some(output.to_string()),
        (None, None) => None,
    }
}

/// Same aggregate clipboard ceiling as Forge. Although captured block output
/// is already bounded per zone, a 256-block selection must not turn one copy
/// gesture into an unexpectedly large UI allocation.
pub const SELECTED_CLIPBOARD_MAX_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedClipboardMode {
    Commands,
    Outputs,
    Blocks,
}

/// Output state supplied to [`selected_clipboard_text`]. `Unavailable` is
/// distinct from `Empty`: silently omitting evicted output would make a
/// multi-block clipboard look complete when it is not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardOutput {
    Available(String),
    Empty,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectedClipboardError {
    Empty,
    OutputUnavailable,
    TooLarge,
    Unsafe,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedClipboard {
    pub text: String,
    pub block_count: usize,
}

/// Aggregate one whole-block selection in terminal order. Commands use one
/// newline (the family's editable command-list form); output and full blocks
/// use one blank line between contributing blocks, matching their visual card
/// grouping. Output-dependent modes fail atomically when any selected block's
/// previously non-blank output is no longer retained or the byte cap would be
/// exceeded.
pub fn selected_clipboard_text<'a, I>(
    blocks: I,
    selection: &BlockSelection,
    mode: SelectedClipboardMode,
    max_bytes: usize,
) -> Result<SelectedClipboard, SelectedClipboardError>
where
    I: IntoIterator<Item = (u64, Option<&'a str>, ClipboardOutput)>,
{
    let mut text = String::new();
    let mut block_count = 0usize;
    for (id, command, output) in blocks {
        if !selection.contains(id) {
            continue;
        }
        let part = match mode {
            SelectedClipboardMode::Commands => command
                .filter(|command| !command.trim().is_empty())
                .map(str::to_string),
            SelectedClipboardMode::Outputs => match output {
                ClipboardOutput::Available(output) if !output.trim().is_empty() => Some(output),
                ClipboardOutput::Available(_) | ClipboardOutput::Empty => None,
                ClipboardOutput::Unavailable => {
                    return Err(SelectedClipboardError::OutputUnavailable);
                }
            },
            SelectedClipboardMode::Blocks => {
                let output = match output {
                    ClipboardOutput::Available(output) => Some(output),
                    ClipboardOutput::Empty => None,
                    ClipboardOutput::Unavailable => {
                        return Err(SelectedClipboardError::OutputUnavailable);
                    }
                };
                block_copy_text(command, output.as_deref())
            }
        };
        let Some(part) = part else {
            continue;
        };
        let payload_unsafe = match mode {
            SelectedClipboardMode::Commands => command_text_is_unsafe(&part),
            SelectedClipboardMode::Outputs | SelectedClipboardMode::Blocks => {
                clipboard_multiline_is_unsafe(&part)
            }
        };
        if payload_unsafe {
            return Err(SelectedClipboardError::Unsafe);
        }
        let separator = if text.is_empty() {
            ""
        } else if mode == SelectedClipboardMode::Commands {
            "\n"
        } else {
            "\n\n"
        };
        let next_len = text
            .len()
            .checked_add(separator.len())
            .and_then(|length| length.checked_add(part.len()))
            .ok_or(SelectedClipboardError::TooLarge)?;
        if next_len > max_bytes {
            return Err(SelectedClipboardError::TooLarge);
        }
        text.push_str(separator);
        text.push_str(&part);
        block_count += 1;
    }
    if text.is_empty() {
        Err(SelectedClipboardError::Empty)
    } else {
        Ok(SelectedClipboard { text, block_count })
    }
}

/// Join already-rendered Markdown snippets for a whole-block selection in
/// terminal order. A thematic break separates blocks, matching anvil/forge.
/// The aggregation is atomic: exceeding the clipboard cap returns an error
/// instead of copying a misleading prefix of the selection.
pub fn selected_markdown_text<I>(
    blocks: I,
    selection: &BlockSelection,
    max_bytes: usize,
) -> Result<SelectedClipboard, SelectedClipboardError>
where
    I: IntoIterator<Item = (u64, String)>,
{
    let mut text = String::new();
    let mut block_count = 0usize;
    for (id, part) in blocks {
        if !selection.contains(id) {
            continue;
        }
        let separator = if text.is_empty() { "" } else { "\n---\n\n" };
        let next_len = text
            .len()
            .checked_add(separator.len())
            .and_then(|length| length.checked_add(part.len()))
            .ok_or(SelectedClipboardError::TooLarge)?;
        if next_len > max_bytes {
            return Err(SelectedClipboardError::TooLarge);
        }
        if clipboard_multiline_is_unsafe(&part) {
            return Err(SelectedClipboardError::Unsafe);
        }
        text.push_str(separator);
        text.push_str(&part);
        block_count += 1;
    }
    if text.is_empty() {
        Err(SelectedClipboardError::Empty)
    } else {
        Ok(SelectedClipboard { text, block_count })
    }
}

/// Proleptic-Gregorian civil date/time for a unix-epoch millisecond
/// timestamp shifted by `offset_secs` (a fixed UTC offset), via Howard
/// Hinnant's `civil_from_days`. Hand-rolled because this crate deliberately
/// carries no date dependency; the offset is applied to the epoch seconds
/// before the civil math, so day rollover across the offset is exact.
fn civil_from_unix_ms(unix_ms: u64, offset_secs: i32) -> (i64, u32, u32, u32, u32, u32) {
    let secs = (unix_ms / 1000) as i64 + i64::from(offset_secs);
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    let hour = (secs_of_day / 3600) as u32;
    let minute = (secs_of_day % 3600 / 60) as u32;
    let second = (secs_of_day % 60) as u32;
    (year, month, day, hour, minute, second)
}

/// `±HH:MM` rendering of a fixed UTC offset in seconds (`+08:00`, `-05:30`;
/// zero is `+00:00`). Sub-minute offset components are truncated.
fn format_offset(offset_secs: i32) -> String {
    let sign = if offset_secs < 0 { '-' } else { '+' };
    let abs = offset_secs.unsigned_abs();
    format!("{sign}{:02}:{:02}", abs / 3600, (abs % 3600) / 60)
}

/// `YYYY-MM-DD HH:MM:SS ±HH:MM` for a unix-epoch millisecond timestamp at a
/// fixed UTC offset — the Markdown export's "Finished" line (family
/// contract: local time with an explicit offset). Pure: the runtime obtains
/// `offset_secs` from [`local_offset_secs`].
pub fn timestamp_at_offset(unix_ms: u64, offset_secs: i32) -> String {
    let (year, month, day, hour, minute, second) = civil_from_unix_ms(unix_ms, offset_secs);
    format!(
        "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} {}",
        format_offset(offset_secs)
    )
}

/// Filename-safe local timestamp used by whole-session exports. Kept beside
/// [`timestamp_at_offset`] so export names and Markdown metadata share the
/// exact same civil-time and UTC-offset arithmetic.
pub fn compact_timestamp_at_offset(unix_ms: u64, offset_secs: i32) -> String {
    let (year, month, day, hour, minute, second) = civil_from_unix_ms(unix_ms, offset_secs);
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

/// Bare `HH:MM:SS` for a unix-epoch millisecond timestamp at a fixed UTC
/// offset — the selected block's badge suffix (family contract: local time,
/// no offset marker on the badge).
pub fn clock_at_offset(unix_ms: u64, offset_secs: i32) -> String {
    let (_, _, _, hour, minute, second) = civil_from_unix_ms(unix_ms, offset_secs);
    format!("{hour:02}:{minute:02}:{second:02}")
}

/// The local timezone's UTC offset in seconds at the given unix-epoch
/// second, via `localtime_r` (so DST is resolved for that instant, not for
/// "now"). Falls back to 0 (UTC) if libc cannot resolve the local time.
pub fn local_offset_secs(unix_secs: i64) -> i32 {
    let time = unix_secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::localtime_r(&time, &mut tm) };
    if result.is_null() {
        0
    } else {
        tm.tm_gmtoff as i32
    }
}

/// Everything the Markdown export needs from one completed zone. Borrowed so
/// callers hand over the zone fields and extracted output without cloning.
pub struct MarkdownBlock<'a> {
    pub command: Option<&'a str>,
    pub output: &'a str,
    /// The output extraction hit its byte cap
    /// (`TerminalState::zone_output_text_capped`), so `output` is not the
    /// whole story; emits the `- Note: output truncated` meta line.
    pub output_truncated: bool,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u64>,
    pub finished_at_ms: Option<u64>,
    /// Fixed UTC offset (seconds) the "Finished" line is rendered at; the
    /// runtime passes [`local_offset_secs`] for the finish instant.
    pub tz_offset_secs: i32,
    pub cwd: Option<&'a str>,
}

/// Render one block as the family's shared Markdown snippet (ember ships the
/// same format — a change here must change there too). Background zones omit
/// the Exit line and the whole "Command:" section; unknown duration /
/// finish time / cwd omit their lines. The contract also defines a
/// `- Note: command reconstructed from screen` meta line (after the
/// truncation note), but frost never emits it: frost commands come only from
/// OSC 133 metadata / prompt extraction at `C`, never from a screen-scrape
/// reconstruction — that line is ember-only.
#[cfg(test)]
fn markdown_export(block: &MarkdownBlock<'_>) -> String {
    markdown_export_with_state(block, false, false, true)
}

/// Markdown export with lifecycle/capture facts that are stored beside the
/// family's shared block fields. These notes keep a retained-but-incomplete
/// OSC 133 lifecycle, a shell-truncated command, or output lost to both
/// retention budgets from looking like complete data.
#[cfg(test)]
pub fn markdown_export_with_state(
    block: &MarkdownBlock<'_>,
    command_truncated: bool,
    output_unavailable: bool,
    completion_observed: bool,
) -> String {
    markdown_export_with_lifecycle(
        block,
        command_truncated,
        output_unavailable,
        !matches!(
            classify(block.command, block.exit_code),
            BlockOutcome::Background
        ),
        if completion_observed {
            CompletionProvenance::ShellReported
        } else {
            CompletionProvenance::BoundaryInferred
        },
    )
}

/// Lifecycle-aware Markdown export used by live zones. The compatibility
/// wrapper above preserves the previous boolean API for callers and tests.
pub fn markdown_export_with_lifecycle(
    block: &MarkdownBlock<'_>,
    command_truncated: bool,
    output_unavailable: bool,
    start_mark_seen: bool,
    provenance: CompletionProvenance,
) -> String {
    let background = matches!(
        classify(block.command, block.exit_code),
        BlockOutcome::Background
    );
    let mut out = String::from("## Command Block\n");

    let mut meta = String::new();
    if !background {
        let exit = match block.exit_code {
            None => "not reported".to_string(),
            Some(code) => match jterm_core::exit_status::signal_name_for_exit(code) {
                Some(signal) => format!("{code} {signal}"),
                None => code.to_string(),
            },
        };
        meta.push_str(&format!("- Exit: {exit}\n"));
    }
    if let Some(ms) = block.duration_ms {
        meta.push_str(&format!("- Duration: {}\n", format_duration(ms)));
    }
    if let Some(ms) = block.finished_at_ms {
        meta.push_str(&format!(
            "- Finished: {}\n",
            timestamp_at_offset(ms, block.tz_offset_secs)
        ));
    }
    if let Some(cwd) = block.cwd {
        // Meta-line values must stay single-line/control-free or they break
        // the line-oriented meta block. Ingest guarantees it: the OSC 133
        // cwd/cwd_url params and the OSC 7 fallback are both rejected on any
        // control character before they reach a zone.
        debug_assert!(
            !cwd.chars().any(char::is_control),
            "zone cwd must be control-free (ingest guarantees it)"
        );
        meta.push_str(&format!("- Cwd: {}\n", markdown_meta_code(cwd)));
    }
    if output_unavailable {
        meta.push_str("- Note: output unavailable (snapshot and scrollback evicted)\n");
    } else if block.output_truncated {
        meta.push_str("- Note: output truncated\n");
    }
    if command_truncated {
        meta.push_str("- Note: command truncated or unavailable\n");
    }
    // Background output was never a command lifecycle, so there is no command
    // completion marker to be missing. Keep this note for incomplete command
    // zones only.
    if !background {
        match (start_mark_seen, provenance) {
            (true, CompletionProvenance::ShellReported) => {}
            (_, CompletionProvenance::JournalRecovered) => {
                meta.push_str("- Completion: recovered from execution journal\n");
            }
            (_, CompletionProvenance::BoundaryInferred) => {
                meta.push_str("- Completion: inferred at next shell boundary\n");
            }
            (false, CompletionProvenance::ShellReported) => {
                meta.push_str("- Completion: shell end observed; start mark missing\n");
            }
            (_, CompletionProvenance::Unknown) => {
                meta.push_str("- Completion: incomplete\n");
            }
        }
    }
    if !meta.is_empty() {
        out.push('\n');
        out.push_str(&meta);
    }

    if !background {
        let command = block.command.unwrap_or_default();
        out.push_str(&format!("\nCommand:\n\n{}\n", fenced(command)));
    }
    out.push_str(&format!("\nOutput:\n\n{}\n", fenced(block.output)));
    out
}

/// Keyboard block navigation over completed zones (`ids` oldest-first, the
/// same set the card gestures select). Up with no live selection enters at the
/// newest block; Down passes through. Up clamps (and remains owned) at the
/// oldest block, while Down past the newest clears selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionNavigation {
    /// Block navigation does not own this key; retain ordinary terminal scroll.
    Passthrough,
    /// Replace the selection with this block and consume the key.
    Select(u64),
    /// Clear the selection and consume the key.
    Clear,
}

#[cfg(test)]
pub fn selection_navigation(ids: &[u64], current: Option<u64>, older: bool) -> SelectionNavigation {
    selection_navigation_with_count(ids, current, usize::from(current.is_some()), older)
}

/// Range-aware block-selection navigation.
///
/// A plain newer step normally collapses a range onto the neighbouring block.
/// At the newest edge there is no neighbour, but clearing a multi-selection in
/// one keystroke is unexpectedly destructive. Contract it to the active block
/// first; the next newer step then performs the ordinary exit.
pub fn selection_navigation_with_count(
    ids: &[u64],
    current: Option<u64>,
    selected_count: usize,
    older: bool,
) -> SelectionNavigation {
    let Some(&newest) = ids.last() else {
        return SelectionNavigation::Passthrough;
    };
    let Some(position) = current.and_then(|id| ids.iter().position(|&zone| zone == id)) else {
        return if older {
            SelectionNavigation::Select(newest)
        } else {
            SelectionNavigation::Passthrough
        };
    };
    if older {
        // The oldest block clamps and still consumes the key; falling through
        // here would unexpectedly scroll while block selection is active.
        SelectionNavigation::Select(ids[position.saturating_sub(1)])
    } else if position + 1 < ids.len() {
        SelectionNavigation::Select(ids[position + 1])
    } else if selected_count > 1 {
        SelectionNavigation::Select(newest)
    } else {
        // Moving down past the newest block exits selection mode, matching the
        // anvil/forge history-canvas contract.
        SelectionNavigation::Clear
    }
}

/// Step the block selection across FAILED zones only (`zones` oldest-first as
/// `(id, is_failed)` — the same [`classify`]-based predicate the scrollbar
/// markers use). No selection, or a dangling one, enters from the edge in the
/// requested direction (newest for `older`, oldest for newer). From a live
/// selection — failed or not — the step goes to the nearest failed zone
/// strictly older/newer, wrapping to the far edge. `None` therefore means
/// there are no failed zones at all. This matches anvil/forge's shared marked-
/// block navigation contract.
pub fn select_failed_neighbor(
    zones: &[(u64, bool)],
    current: Option<u64>,
    older: bool,
) -> Option<u64> {
    let oldest_failed = || zones.iter().find(|&&(_, failed)| failed).map(|&(id, _)| id);
    let newest_failed = || {
        zones
            .iter()
            .rev()
            .find(|&&(_, failed)| failed)
            .map(|&(id, _)| id)
    };
    let position = current.and_then(|id| zones.iter().position(|&(zone, _)| zone == id));
    if older {
        position
            .and_then(|position| {
                zones[..position]
                    .iter()
                    .rev()
                    .find(|&&(_, failed)| failed)
                    .map(|&(id, _)| id)
            })
            .or_else(newest_failed)
    } else {
        position
            .and_then(|position| {
                zones[position + 1..]
                    .iter()
                    .find(|&&(_, failed)| failed)
                    .map(|&(id, _)| id)
            })
            .or_else(oldest_failed)
    }
}

/// Byte budget for one exact captured command entering the Agent context or
/// the guarded Retry replay. Identical to the terminal's 16 KiB capture cap:
/// an untruncated captured command always fits, so a violation here means the
/// caller bypassed capture.
pub const FAILED_BLOCK_COMMAND_MAX_BYTES: usize = 16 * 1024;

/// An execution-authorizing action needs an independently observed local
/// shell cwd (ember's rule, unchanged). OSC 7/133 cwd values remain useful
/// display/context data, but because any PTY program can emit them they
/// cannot validate themselves: `recorded` (the block's own cwd) must be an
/// absolute path equal to the shell process's current directory, and to the
/// terminal's latest reported cwd when one exists. SSH/tmux-style wrappers
/// fail closed because their local process cwd does not describe the reported
/// workspace; those need an explicit remote execution backend.
pub fn verified_local_command_cwd(
    recorded: &str,
    reported: Option<&str>,
    process: Option<&str>,
) -> bool {
    let recorded = std::path::Path::new(recorded);
    recorded.is_absolute()
        && process.is_some_and(|process| std::path::Path::new(process) == recorded)
        && reported.is_none_or(|reported| std::path::Path::new(reported) == recorded)
}

/// Why a failed completed block cannot start a Fix/Explain Agent task. The
/// caller classifies first ([`classify`] must be [`BlockOutcome::Failed`]);
/// these reasons cover only what Agent context and cwd provenance need beyond
/// a failed outcome. A truncated capture is not the command that ran, and a
/// missing recorded cwd makes the task's working directory unverifiable.
pub fn failed_block_agent_disabled_reason(
    command: Option<&str>,
    command_truncated: bool,
    cwd: Option<&str>,
) -> Option<&'static str> {
    if command_truncated {
        return Some("the command capture is truncated or unavailable");
    }
    let Some(command) = command.filter(|command| !command.trim().is_empty()) else {
        return Some("the block has no command");
    };
    if command.len() > FAILED_BLOCK_COMMAND_MAX_BYTES {
        return Some("the command exceeds the Agent context limit");
    }
    if command_text_is_unsafe(command) {
        return Some("the command contains control or visual-spoofing characters");
    }
    if cwd.is_none_or(|cwd| cwd.trim().is_empty()) {
        return Some("the command working directory is unavailable");
    }
    if cwd.is_some_and(|cwd| {
        cwd.contains('\u{fffd}')
            || cwd.chars().any(char::is_control)
            || jterm_core::review_input::contains_visual_spoofing(cwd)
    }) {
        return Some(
            "the command working directory contains control or visual-spoofing characters",
        );
    }
    None
}

/// Why a failed block's exact command cannot be replayed into its source
/// pane. Retry is execution, so it composes the Agent provenance rules with
/// two stronger ones: the command must be a single line (a multi-line replay
/// could smuggle extra executions past the user's review), and the recorded
/// cwd must match an independently observed local shell cwd
/// ([`verified_local_command_cwd`]). Prompt ownership (idle shell, empty
/// prompt, bracketed paste) is checked live by the caller.
pub fn retry_replay_disabled_reason(
    command: Option<&str>,
    command_truncated: bool,
    recorded_cwd: Option<&str>,
    reported_cwd: Option<&str>,
    process_cwd: Option<&str>,
) -> Option<&'static str> {
    if let Some(reason) =
        failed_block_agent_disabled_reason(command, command_truncated, recorded_cwd)
    {
        return Some(reason);
    }
    let command = command.expect("Agent eligibility guarantees a command");
    if command
        .trim_end_matches(['\r', '\n'])
        .chars()
        .any(|ch| matches!(ch, '\r' | '\n'))
    {
        return Some("replay is disabled for multiline commands");
    }
    let recorded = recorded_cwd.expect("Agent eligibility guarantees a cwd");
    if !verified_local_command_cwd(recorded, reported_cwd, process_cwd) {
        return Some("the recorded cwd does not match the shell's current directory");
    }
    None
}

/// Hard cap on the hits one block search returns; the scan stops early once
/// it is reached (the query can always be refined).
pub const BLOCK_SEARCH_HIT_CAP: usize = 500;

/// Maximum original-case command/output payload retained while a block-search
/// index is prepared. Sources are collected newest-first, so hitting this cap
/// drops older zones before they can accumulate unbounded live-row fallbacks.
pub const BLOCK_SEARCH_SOURCE_MAX_BYTES: usize = 8 * 1024 * 1024;

/// Maximum heap resident bytes of a completed block-search cache. This counts
/// every original/lowercase String allocation plus the cache Vec allocation;
/// query scans therefore have a stable upper bound independent of scrollback.
pub const BLOCK_SEARCH_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Character cap of a hit's matching-line preview.
pub const BLOCK_SEARCH_LINE_CHARS: usize = 200;

/// Character cap of a hit's command preview.
pub const BLOCK_SEARCH_COMMAND_CHARS: usize = 80;

/// Maximum query payload accepted by cross-block search. Regex compilation is
/// linear-time in `regex`, but an unbounded expression would still let a paste
/// allocate an unexpectedly large automaton on the UI thread.
pub const BLOCK_SEARCH_QUERY_MAX_BYTES: usize = 4 * 1024;

/// Heap ceiling used by the regex compiler for one block-search expression.
/// This is deliberately much smaller than the text index: a query is control
/// input, while indexed output is already bounded independently.
pub const BLOCK_SEARCH_REGEX_SIZE_LIMIT: usize = 2 * 1024 * 1024;

/// Bound the picker-owned query while retaining one complete UTF-8 scalar
/// past the accepted limit. The sentinel preserves a visible `TooLong` error
/// and Backspace recovery without keeping an arbitrary clipboard paste alive.
pub fn bounded_block_search_query(mut query: String) -> String {
    if query.len() <= BLOCK_SEARCH_QUERY_MAX_BYTES {
        crate::block_query::normalize_block_spaces(&mut query);
    }
    // Four extra bytes always fit the first scalar that crosses the limit.
    let mut query = crate::review_text::bound_input_line(&query, BLOCK_SEARCH_QUERY_MAX_BYTES + 4);
    if query.len() > BLOCK_SEARCH_QUERY_MAX_BYTES {
        let mut end = BLOCK_SEARCH_QUERY_MAX_BYTES + 1;
        while !query.is_char_boundary(end) {
            end += 1;
        }
        query.truncate(end);
        return query.into_boxed_str().into_string();
    }
    query
}

/// Validate the original byte payload before trimming. Empty-query metadata
/// browse paths use this too, closing the whitespace-only bypass.
pub fn validated_block_search_query(query: &str) -> Result<&str, BlockSearchQueryError> {
    if query.len() > BLOCK_SEARCH_QUERY_MAX_BYTES {
        Err(BlockSearchQueryError::TooLong)
    } else if crate::review_text::contains_spoofing_or_replacement(query) {
        Err(BlockSearchQueryError::Unsafe)
    } else {
        Ok(query.trim())
    }
}

/// Matching controls for one cross-block query. The default preserves the
/// original family behavior (case-insensitive literal substring search).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlockSearchOptions {
    pub case_sensitive: bool,
    pub regex: bool,
    /// Require the complete match to be delimited by non-word characters or
    /// a line edge, using the same Unicode boundaries as terminal Find.
    pub whole_word: bool,
    /// Stop at the first eligible match in each block, before the hit cap.
    pub one_per_block: bool,
}

/// Text surfaces included in one block-search pass. Scope is applied before
/// the hit cap, so command-heavy history cannot crowd output-only results out
/// of the bounded result set (and vice versa).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlockSearchScope {
    #[default]
    All,
    Command,
    Output,
}

impl BlockSearchScope {
    pub fn includes_command(self) -> bool {
        matches!(self, Self::All | Self::Command)
    }

    pub fn includes_output(self) -> bool {
        matches!(self, Self::All | Self::Output)
    }

    pub fn cycled(self) -> Self {
        match self {
            Self::All => Self::Command,
            Self::Command => Self::Output,
            Self::Output => Self::All,
        }
    }
}

/// A query can fail before any block text is scanned. Keeping this separate
/// from an empty result lets the picker explain invalid input instead of
/// falsely claiming that no block matched it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlockSearchQueryError {
    TooLong,
    Unsafe,
    InvalidRegex(String),
}

impl std::fmt::Display for BlockSearchQueryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLong => write!(
                formatter,
                "Query is too long (maximum {} bytes)",
                BLOCK_SEARCH_QUERY_MAX_BYTES
            ),
            Self::Unsafe => write!(
                formatter,
                "Query contains control or visual-spoofing characters"
            ),
            Self::InvalidRegex(error) => write!(formatter, "Invalid regular expression: {error}"),
        }
    }
}

/// One row of the cross-block search picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockSearchHit {
    pub zone_id: u64,
    /// False when the match is on the command line itself.
    pub is_output_line: bool,
    /// 1-based output line number of the match; 0 for command-line hits
    /// (`is_output_line` is the discriminator).
    pub line_no: usize,
    /// Character range of the first match in the complete, unclipped logical
    /// line. The range is 0-based, end-exclusive, and counts Unicode scalar
    /// values from the original-case text (not bytes in its lowercase cache).
    /// Filter-only browse rows carry `None` because no query was matched.
    pub match_span: Option<Range<usize>>,
    /// Byte offsets in the cached original command or output. Commands include
    /// all their lines. Output rows omit the line terminator.
    pub source_bytes: Range<usize>,
    /// Absolute bytes of the original match in that same cache field. A
    /// zero-width regex has an empty range, and a browse row has no match.
    pub matched_bytes: Option<Range<usize>>,
    /// Visible match bytes in `line_text`, excluding clipping ellipses.
    pub preview_match: Option<Range<usize>>,
    /// The matching line, clipped to [`BLOCK_SEARCH_LINE_CHARS`].
    pub line_text: String,
    /// The zone's command line, clipped to [`BLOCK_SEARCH_COMMAND_CHARS`]
    /// (empty for background zones).
    pub command_preview: String,
}

/// Rows of the block-search hit list that are worth building widgets for.
///
/// The picker can hold [`BLOCK_SEARCH_HIT_CAP`] hits, but its panel shows on
/// the order of a dozen. Rendering all of them rebuilt thousands of widgets on
/// every redraw — including redraws driven by output in the pane *behind* the
/// overlay — so a broad query made the picker sluggish in proportion to how
/// many results it found.
///
/// The window is a page anchored on `selected` and is deliberately much larger
/// than the visible area: the list stays inside a scrollable, so a page bigger
/// than the viewport keeps the wheel and the drag scrollbar working normally
/// and only shifts when the highlight leaves the page. Callers must map
/// `selected` into the returned range before computing a scroll fraction —
/// see [`block_search_window_offset`].
pub fn block_search_view_window(
    len: usize,
    selected: usize,
    max_rows: usize,
) -> std::ops::Range<usize> {
    if len == 0 || max_rows == 0 {
        return 0..0;
    }
    if len <= max_rows {
        return 0..len;
    }
    let selected = selected.min(len - 1);
    // Center the highlight in the page, then clamp so the page always holds
    // exactly `max_rows` rows and never runs past either end.
    let half = max_rows / 2;
    let start = selected.saturating_sub(half).min(len - max_rows);
    start..start + max_rows
}

/// Scroll fraction that puts `selected` at the same relative position inside
/// the rendered window that it occupies in the window's row span.
///
/// The list widget only contains the windowed rows, so a fraction computed
/// against the full hit count would scroll to the wrong place — which is
/// exactly what keeping the highlight visible depends on.
pub fn block_search_window_offset(window: &std::ops::Range<usize>, selected: usize) -> f32 {
    let rows = window.len();
    if rows <= 1 {
        return 0.0;
    }
    let local = selected.clamp(window.start, window.end - 1) - window.start;
    local as f32 / (rows - 1) as f32
}

/// Owned, original-case input to the background block-search cache builder.
/// The UI thread extracts only a bounded newest-first set; lowercasing happens
/// after this value has moved to a worker.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlockSearchSource {
    pub zone_id: u64,
    pub command: Option<String>,
    pub output: Option<String>,
    pub output_partial: bool,
    pub command_truncated: bool,
}

impl BlockSearchSource {
    pub fn new(zone_id: u64, command: Option<String>, output: Option<String>) -> Self {
        Self {
            zone_id,
            command,
            output,
            output_partial: false,
            command_truncated: false,
        }
    }

    fn payload_bytes(&self) -> usize {
        self.command.as_ref().map_or(0, String::capacity)
            + self.output.as_ref().map_or(0, String::capacity)
    }
}

/// Bounded source snapshot, stored newest-first so both source and cache
/// budgets always preserve the most recent command blocks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlockSearchSourceSnapshot {
    pub sources: Vec<BlockSearchSource>,
    pub older_not_indexed: bool,
    pub resident_bytes: usize,
}

/// Consume a lazy newest-first source stream under the actual retained heap
/// budget: the Vec allocation and every owned String capacity are counted.
/// Laziness matters because older live rows must not be rendered into
/// throwaway Strings after the first over-budget source.
pub fn bounded_block_search_sources(
    sources_newest_first: impl IntoIterator<Item = BlockSearchSource>,
    max_bytes: usize,
) -> BlockSearchSourceSnapshot {
    let mut sources = Vec::new();
    let mut payload_bytes = 0usize;
    let mut older_not_indexed = false;
    for source in sources_newest_first {
        let minimum_vec_bytes = sources
            .len()
            .saturating_add(1)
            .saturating_mul(std::mem::size_of::<BlockSearchSource>());
        let Some(next_bytes) = payload_bytes
            .checked_add(source.payload_bytes())
            .and_then(|bytes| bytes.checked_add(minimum_vec_bytes))
        else {
            older_not_indexed = true;
            break;
        };
        if next_bytes > max_bytes {
            older_not_indexed = true;
            break;
        }
        payload_bytes += source.payload_bytes();
        sources.push(source);
    }
    sources = sources.into_boxed_slice().into_vec();
    while payload_bytes.saturating_add(
        sources
            .capacity()
            .saturating_mul(std::mem::size_of::<BlockSearchSource>()),
    ) > max_bytes
    {
        let Some(removed) = sources.pop() else {
            break;
        };
        payload_bytes = payload_bytes.saturating_sub(removed.payload_bytes());
        older_not_indexed = true;
        sources = sources.into_boxed_slice().into_vec();
    }
    let resident_bytes = payload_bytes.saturating_add(
        sources
            .capacity()
            .saturating_mul(std::mem::size_of::<BlockSearchSource>()),
    );
    BlockSearchSourceSnapshot {
        sources,
        older_not_indexed,
        resident_bytes,
    }
}

/// One zone's precomputed text for [`search_blocks`] (ember's
/// `CachedBlockSearchRecord`). Built ONCE per picker-open — the picker
/// closes on any session churn, so the cache can never outlive its session
/// — and each keystroke then only rescans these strings instead of
/// re-extracting terminal output. The lowercase copies are precomputed here
/// so a query run allocates nothing beyond its needle and its hits.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CachedBlockSearchZone {
    pub zone_id: u64,
    /// The zone's command, original case; `None` for background zones
    /// (absent or blank command).
    pub command: Option<String>,
    /// Lowercased `command`, for case-insensitive matching.
    pub command_lowercase: Option<String>,
    /// The zone's output, original case (the captured-snapshot-first
    /// extraction — exactly what the copy paths would read); `None` when it
    /// has none.
    pub output: Option<String>,
    /// Lowercased `output`. Unicode lowercasing never adds or removes line
    /// breaks, so `output.lines()` and `output_lowercase.lines()` stay in
    /// step and hits can report original-case line text.
    pub output_lowercase: Option<String>,
    /// Bulk copy must account for gaps even in an eligible block with no hits.
    pub output_partial: bool,
    pub command_truncated: bool,
}

impl CachedBlockSearchZone {
    /// Normalize one zone at cache-build time: a blank command counts as
    /// none (background zone), and the lowercase copies are precomputed.
    #[cfg(test)]
    pub fn new(zone_id: u64, command: Option<&str>, output: Option<String>) -> Self {
        Self::from_source(BlockSearchSource::new(
            zone_id,
            command.map(str::to_string),
            output,
        ))
    }

    fn from_source(source: BlockSearchSource) -> Self {
        let command = source.command.filter(|command| !command.trim().is_empty());
        let command_lowercase = command.as_deref().map(str::to_lowercase);
        let output_lowercase = source.output.as_deref().map(str::to_lowercase);
        Self {
            zone_id: source.zone_id,
            command,
            command_lowercase,
            output: source.output,
            output_lowercase,
            output_partial: source.output_partial,
            command_truncated: source.command_truncated,
        }
    }

    /// Output rows are slices yielded by this cache entry's `output.lines()`.
    /// Resolve the exact occurrence in O(1), even with repeated identical rows
    /// or mixed LF and CRLF. A command browse preview may show only one line.
    fn source_bytes(&self, is_output_line: bool, line: &str) -> Range<usize> {
        if is_output_line {
            let output = self.output.as_deref().expect("output hit has a source");
            let start = line.as_ptr() as usize - output.as_ptr() as usize;
            start..start + line.len()
        } else {
            0..self
                .command
                .as_ref()
                .expect("command hit has a source")
                .len()
        }
    }

    fn payload_bytes(&self) -> usize {
        self.command.as_ref().map_or(0, String::capacity)
            + self.command_lowercase.as_ref().map_or(0, String::capacity)
            + self.output.as_ref().map_or(0, String::capacity)
            + self.output_lowercase.as_ref().map_or(0, String::capacity)
    }
}

/// Result installed after the background lowercasing pass. `zones` retains
/// the search engine's historical oldest-first order even though both budgets
/// preferentially keep newest sources.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlockSearchCacheBuild {
    pub zones: Vec<CachedBlockSearchZone>,
    pub older_not_indexed: bool,
    pub partial_outputs: usize,
    pub resident_bytes: usize,
}

/// Build the lowercase cache under an exact retained-heap budget. This is a
/// pure CPU pass intended for `spawn_blocking`; original Strings move into the
/// cache instead of being cloned a second time.
pub fn build_block_search_cache(
    snapshot: BlockSearchSourceSnapshot,
    max_bytes: usize,
) -> BlockSearchCacheBuild {
    let zones = Vec::with_capacity(snapshot.sources.len());
    let vec_bytes = zones
        .capacity()
        .saturating_mul(std::mem::size_of::<CachedBlockSearchZone>());
    let mut build = BlockSearchCacheBuild {
        older_not_indexed: snapshot.older_not_indexed,
        resident_bytes: vec_bytes,
        zones,
        partial_outputs: 0,
    };
    if vec_bytes > max_bytes {
        build.older_not_indexed |= !snapshot.sources.is_empty();
        return build;
    }

    for source in snapshot.sources {
        let output_partial = source.output_partial;
        let zone = CachedBlockSearchZone::from_source(source);
        let bytes = zone.payload_bytes();
        if build.resident_bytes.saturating_add(bytes) > max_bytes {
            build.older_not_indexed = true;
            break;
        }
        build.resident_bytes += bytes;
        build.partial_outputs += usize::from(output_partial);
        build.zones.push(zone);
    }
    build.zones.reverse();
    build
}

/// A finished block search: hits (newest zones first) plus whether the
/// [`BLOCK_SEARCH_HIT_CAP`] stopped the scan with matches unreported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockSearchResults {
    pub hits: Vec<BlockSearchHit>,
    pub capped: bool,
}

/// Clip `text` to `max_chars` characters, marking the cut with an ellipsis.
fn clipped(text: &str, max_chars: usize) -> String {
    // Only the prefix and one overflow scalar determine whether to clip.
    if text.chars().nth(max_chars).is_none() {
        text.to_string()
    } else {
        let mut short: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        short.push('…');
        short
    }
}

pub(crate) fn display_block_search_text(text: &str) -> String {
    crate::review_text::visible_bounded(text, 8 * 1024)
}

fn first_meaningful_line(
    text: &str,
    mut keep_searching: impl FnMut() -> bool,
) -> Option<(usize, &str)> {
    text.lines()
        .enumerate()
        .take_while(|_| keep_searching())
        .find(|(_, line)| !line.trim().is_empty())
}

/// Build the one representative row used when an empty query browses a
/// metadata-filtered block list. Only real, non-blank text may become a row:
/// command scope never borrows output, output scope never borrows a command,
/// and a commandless/outputless background record is not a synthetic hit.
///
/// Output line numbers retain their position in the captured text even when
/// leading blank lines are skipped, so revealing a browse row still lands on
/// the line that supplied its preview.
pub fn metadata_block_search_hit(
    zone: &CachedBlockSearchZone,
    scope: BlockSearchScope,
) -> Option<BlockSearchHit> {
    metadata_block_search_hit_cancellable(zone, scope, &mut || true)
}

fn metadata_block_search_hit_cancellable<F: FnMut() -> bool>(
    zone: &CachedBlockSearchZone,
    scope: BlockSearchScope,
    keep_searching: &mut F,
) -> Option<BlockSearchHit> {
    let command = if scope.includes_command() {
        zone.command.as_deref().and_then(|text| {
            first_meaningful_line(text, &mut *keep_searching).map(|(_, line)| line)
        })
    } else {
        None
    };
    // Command-only browsing and All rows with a command must not scan output.
    // Output browsing still checks cancellation between leading blank lines.
    let output = |keep_searching: &mut F| {
        zone.output
            .as_deref()
            .and_then(|text| first_meaningful_line(text, keep_searching))
            .map(|(index, line)| (line, index + 1))
    };
    let (line_text, is_output_line, line_no) = match scope {
        BlockSearchScope::All => command
            .map(|line| (line, false, 0))
            .or_else(|| output(keep_searching).map(|(line, line_no)| (line, true, line_no)))?,
        BlockSearchScope::Command => (command?, false, 0),
        BlockSearchScope::Output => {
            let (line, line_no) = output(keep_searching)?;
            (line, true, line_no)
        }
    };
    Some(BlockSearchHit {
        zone_id: zone.zone_id,
        is_output_line,
        line_no,
        match_span: None,
        source_bytes: zone.source_bytes(is_output_line, line_text),
        matched_bytes: None,
        preview_match: None,
        line_text: clipped(line_text, BLOCK_SEARCH_LINE_CHARS),
        command_preview: clipped(
            zone.command.as_deref().unwrap_or_default(),
            BLOCK_SEARCH_COMMAND_CHARS,
        ),
    })
}

/// Both offsets refer to the same original text, before preview clipping.
struct LineMatch {
    chars: Range<usize>,
    bytes: Range<usize>,
}

impl LineMatch {
    fn from_bytes(text: &str, bytes: Range<usize>) -> Self {
        let start = text[..bytes.start].chars().count();
        let end = start + text[bytes.clone()].chars().count();
        Self {
            chars: start..end,
            bytes,
        }
    }
}

enum BlockSearchEngine {
    LiteralSensitive(String),
    LiteralInsensitive(String),
    Regex(regex::Regex),
}

struct BlockSearchMatcher {
    engine: BlockSearchEngine,
    one_per_block: bool,
}

impl BlockSearchMatcher {
    fn literal_insensitive(query: &str) -> Option<Self> {
        let query = query.trim();
        (!query.is_empty()).then(|| Self {
            engine: BlockSearchEngine::LiteralInsensitive(query.to_lowercase()),
            one_per_block: false,
        })
    }

    fn compile(
        query: &str,
        options: BlockSearchOptions,
    ) -> Result<Option<Self>, BlockSearchQueryError> {
        let query = validated_block_search_query(query)?;
        if query.is_empty() {
            return Ok(None);
        }
        let engine = if options.regex || options.whole_word {
            let pattern = if options.regex {
                std::borrow::Cow::Borrowed(query)
            } else {
                std::borrow::Cow::Owned(regex::escape(query))
            };
            let regex = crate::search::compile_search_regex(&pattern, options.whole_word, |expr| {
                regex::RegexBuilder::new(expr)
                    .case_insensitive(!options.case_sensitive)
                    .size_limit(BLOCK_SEARCH_REGEX_SIZE_LIMIT)
                    .build()
            })
            .map_err(|error| {
                BlockSearchQueryError::InvalidRegex(jterm_core::review_input::safe_inline_display(
                    &error.to_string(),
                    crate::review_text::MAX_REGEX_ERROR_BYTES,
                ))
            })?;
            BlockSearchEngine::Regex(regex)
        } else if options.case_sensitive {
            BlockSearchEngine::LiteralSensitive(query.to_string())
        } else {
            BlockSearchEngine::LiteralInsensitive(query.to_lowercase())
        };
        Ok(Some(Self {
            engine,
            one_per_block: options.one_per_block,
        }))
    }

    fn find(&self, text: &str, lowercase: Option<&str>) -> Option<LineMatch> {
        match &self.engine {
            BlockSearchEngine::LiteralSensitive(needle) => text
                .find(needle)
                .map(|start| LineMatch::from_bytes(text, start..start + needle.len())),
            BlockSearchEngine::LiteralInsensitive(needle) => {
                let lowercase = lowercase?;
                lowercase
                    .match_indices(needle)
                    .next()
                    .and_then(|(start, matched)| {
                        original_match_span_at(text, start..start.saturating_add(matched.len()))
                    })
            }
            BlockSearchEngine::Regex(regex) => regex
                .find(text)
                .map(|matched| LineMatch::from_bytes(text, matched.range())),
        }
    }
}

/// Map a byte range in a precomputed lowercase string back to the original
/// line. Unicode lowercasing can expand one scalar, so the range cannot be
/// copied directly.
fn original_match_span_at(text: &str, lowercase_range: Range<usize>) -> Option<LineMatch> {
    let mut lower_cursor = 0usize;
    let mut original_start = None;
    for (index, (byte, character)) in text.char_indices().enumerate() {
        let expanded_bytes: usize = character.to_lowercase().map(char::len_utf8).sum();
        lower_cursor = lower_cursor.saturating_add(expanded_bytes);
        if lower_cursor > lowercase_range.start {
            let (char_start, byte_start) = *original_start.get_or_insert((index, byte));
            if lower_cursor >= lowercase_range.end {
                return Some(LineMatch {
                    chars: char_start..index + 1,
                    bytes: byte_start..byte + character.len_utf8(),
                });
            }
        }
    }
    None
}

/// Clip around the original match. Offsets for highlighting and copying
/// come from the same occurrence, even with repeated text in the preview.
fn clipped_around_match(
    text: &str,
    matched: &LineMatch,
    max_chars: usize,
) -> (String, Option<Range<usize>>) {
    let match_start = matched.chars.start;
    // No suffix beyond one preview width can affect the window.
    let total = match_start
        + text[matched.bytes.start..]
            .chars()
            .take(max_chars + 1)
            .count();
    if total <= max_chars {
        return (
            text.to_string(),
            (!matched.bytes.is_empty()).then(|| matched.bytes.clone()),
        );
    }
    if max_chars == 0 {
        return (String::new(), None);
    }
    if max_chars <= 2 {
        return ("…".to_string(), None);
    }
    let inner = max_chars - 2;
    let match_end = matched.chars.end;
    let visible_match = match_end.saturating_sub(match_start).min(inner);
    let context = inner.saturating_sub(visible_match);
    let mut start = match_start
        .saturating_sub(context / 3)
        .min(total.saturating_sub(inner));
    let mut end = start.saturating_add(inner).min(total);
    // A long needle may consume the whole preview. Prefer its beginning, but
    // never let an otherwise-short match fall outside the chosen window.
    if visible_match < inner && end < match_end {
        end = match_end;
        start = end.saturating_sub(inner);
    }
    // Spend the second ellipsis' character budget on content when the window
    // naturally reaches either edge of the line.
    if start == 0 {
        end = end.saturating_add(1).min(total);
    } else if end == total {
        start = start.saturating_sub(1);
    }
    // Walk from the known match boundary. A hit near the end of a long
    // line must not rescan its entire prefix to assemble a short preview.
    let left_bytes: usize = text[..matched.bytes.start]
        .chars()
        .rev()
        .take(match_start - start)
        .map(char::len_utf8)
        .sum();
    let right_bytes: usize = text[matched.bytes.start..]
        .chars()
        .take(end - match_start)
        .map(char::len_utf8)
        .sum();
    let mut clipped = String::new();
    if start > 0 {
        clipped.push('…');
    }
    let visible_start = clipped.len() + left_bytes;
    let visible_len = matched.bytes.len().min(right_bytes);
    let visible = (visible_len > 0).then_some(visible_start..visible_start + visible_len);
    clipped.push_str(&text[matched.bytes.start - left_bytes..matched.bytes.start + right_bytes]);
    if end < total {
        clipped.push('…');
    }
    (clipped, visible)
}

/// Case-insensitive substring search across every cached zone's command
/// line and output lines. `cache` comes oldest-first (the zone deque's
/// order); hits are emitted newest zones first, a zone's command hit before
/// its output hits, output hits in line order. Matching runs entirely
/// against the precomputed lowercase copies (ember's per-open cache design)
/// — beyond the lowercased needle, allocations happen only for hits. A
/// blank query matches nothing — an empty picker, not the whole history.
#[allow(dead_code)] // Compatibility/default surface; the app uses explicit options.
pub fn search_blocks(cache: &[CachedBlockSearchZone], query: &str) -> BlockSearchResults {
    search_blocks_with_matcher(
        cache,
        BlockSearchMatcher::literal_insensitive(query),
        BlockSearchScope::All,
        |_| true,
    )
}

/// [`search_blocks`] with a zero-allocation zone predicate. The UI uses this
/// for outcome/slow/bookmark filters without cloning cached multi-megabyte
/// output strings or letting excluded newer zones consume the hit cap.
#[allow(dead_code)] // Compatibility/default surface; the app uses explicit options.
pub fn search_blocks_filtered(
    cache: &[CachedBlockSearchZone],
    query: &str,
    include_zone: impl FnMut(u64) -> bool,
) -> BlockSearchResults {
    search_blocks_with_matcher(
        cache,
        BlockSearchMatcher::literal_insensitive(query),
        BlockSearchScope::All,
        include_zone,
    )
}

/// Search with explicit case/regex controls. Regexes use Rust's linear-time
/// engine, a bounded compiler, and one compilation per query rather than per
/// line. Invalid/oversized queries are returned distinctly from zero hits.
#[allow(dead_code)] // Compatibility/default scope; the app supplies scope + metadata filters.
pub fn search_blocks_with_options(
    cache: &[CachedBlockSearchZone],
    query: &str,
    options: BlockSearchOptions,
) -> Result<BlockSearchResults, BlockSearchQueryError> {
    let matcher = BlockSearchMatcher::compile(query, options)?;
    Ok(search_blocks_with_matcher(
        cache,
        matcher,
        BlockSearchScope::All,
        |_| true,
    ))
}

/// Option-aware counterpart of [`search_blocks_filtered`].
#[allow(dead_code)] // Compatibility/default scope; the app uses the scope-aware counterpart.
pub fn search_blocks_with_options_filtered(
    cache: &[CachedBlockSearchZone],
    query: &str,
    options: BlockSearchOptions,
    include_zone: impl FnMut(u64) -> bool,
) -> Result<BlockSearchResults, BlockSearchQueryError> {
    search_blocks_with_options_filtered_in_scope(
        cache,
        query,
        options,
        BlockSearchScope::All,
        include_zone,
    )
}

/// Option-aware search whose surface scope is enforced before the result cap.
#[allow(dead_code)] // Compatibility surface; the interactive browser also supports cancellation.
pub fn search_blocks_with_options_filtered_in_scope(
    cache: &[CachedBlockSearchZone],
    query: &str,
    options: BlockSearchOptions,
    scope: BlockSearchScope,
    include_zone: impl FnMut(u64) -> bool,
) -> Result<BlockSearchResults, BlockSearchQueryError> {
    let matcher = BlockSearchMatcher::compile(query, options)?;
    Ok(search_blocks_with_matcher(
        cache,
        matcher,
        scope,
        include_zone,
    ))
}

/// Browser/search worker entry point. A blank query lists one representative
/// row per retained text block, newest first. Cancellation is observed before
/// compilation and between output lines, including lines with no match.
/// Partial results are never published when a newer request supersedes this one.
pub fn browse_or_search_blocks(
    cache: &[CachedBlockSearchZone],
    query: &str,
    options: BlockSearchOptions,
    scope: BlockSearchScope,
    mut include_zone: impl FnMut(u64) -> bool,
    mut keep_searching: impl FnMut() -> bool,
) -> Option<Result<BlockSearchResults, BlockSearchQueryError>> {
    if !keep_searching() {
        return None;
    }
    let matcher = match BlockSearchMatcher::compile(query, options) {
        Ok(matcher) => matcher,
        Err(error) => return Some(Err(error)),
    };
    if matcher.is_some() {
        return search_blocks_with_matcher_cancellable(
            cache,
            matcher,
            scope,
            include_zone,
            keep_searching,
        )
        .map(Ok);
    }

    let mut results = BlockSearchResults {
        hits: Vec::new(),
        capped: false,
    };
    for zone in cache.iter().rev() {
        if !keep_searching() {
            return None;
        }
        if !include_zone(zone.zone_id) {
            continue;
        }
        let Some(hit) = metadata_block_search_hit_cancellable(zone, scope, &mut keep_searching)
        else {
            continue;
        };
        if results.hits.len() >= BLOCK_SEARCH_HIT_CAP {
            results.capped = true;
            break;
        }
        results.hits.push(hit);
    }
    keep_searching().then_some(Ok(results))
}

fn search_blocks_with_matcher(
    cache: &[CachedBlockSearchZone],
    matcher: Option<BlockSearchMatcher>,
    scope: BlockSearchScope,
    include_zone: impl FnMut(u64) -> bool,
) -> BlockSearchResults {
    search_blocks_with_matcher_cancellable(cache, matcher, scope, include_zone, || true)
        .expect("an uncancelled search always returns a result")
}

fn search_blocks_with_matcher_cancellable(
    cache: &[CachedBlockSearchZone],
    matcher: Option<BlockSearchMatcher>,
    scope: BlockSearchScope,
    mut include_zone: impl FnMut(u64) -> bool,
    mut keep_searching: impl FnMut() -> bool,
) -> Option<BlockSearchResults> {
    let mut results = BlockSearchResults {
        hits: Vec::new(),
        capped: false,
    };
    let Some(matcher) = matcher else {
        return Some(results);
    };
    'zones: for zone in cache.iter().rev() {
        if !keep_searching() {
            return None;
        }
        if !include_zone(zone.zone_id) {
            continue;
        }
        // Shared by the zone's hits; computed only when one exists.
        let mut command_preview: Option<String> = None;
        let mut preview = |command: Option<&str>| -> String {
            command_preview
                .get_or_insert_with(|| {
                    clipped(command.unwrap_or_default(), BLOCK_SEARCH_COMMAND_CHARS)
                })
                .clone()
        };
        let command_hit = zone
            .command_lowercase
            .as_deref()
            .zip(zone.command.as_deref())
            .into_iter()
            .filter(|_| scope.includes_command())
            .filter_map(|(lowercase, command)| {
                matcher
                    .find(command, Some(lowercase))
                    .map(|span| (false, 0usize, command, span))
            });
        // Gate before constructing the line iterator: filtering inside
        // `filter_map` still walks the entire cached output in Command scope.
        let output_lines = zone
            .output
            .as_deref()
            .filter(|_| scope.includes_output())
            .into_iter()
            .flat_map(str::lines);
        let lowercase_lines = zone
            .output_lowercase
            .as_deref()
            .into_iter()
            .flat_map(str::lines);
        let output_hits = output_lines
            .zip(lowercase_lines)
            .take_while(|_| keep_searching())
            .enumerate()
            .filter_map(|(index, (line, lowercase))| {
                matcher
                    .find(line, Some(lowercase))
                    .map(|span| (true, index + 1, line, span))
            });
        for (is_output_line, line_no, line, matched) in command_hit.chain(output_hits) {
            if results.hits.len() >= BLOCK_SEARCH_HIT_CAP {
                results.capped = true;
                break 'zones;
            }
            let command_preview = preview(zone.command.as_deref());
            let source_bytes = zone.source_bytes(is_output_line, line);
            let matched_bytes =
                source_bytes.start + matched.bytes.start..source_bytes.start + matched.bytes.end;
            let (line_text, preview_match) =
                clipped_around_match(line, &matched, BLOCK_SEARCH_LINE_CHARS);
            results.hits.push(BlockSearchHit {
                zone_id: zone.zone_id,
                is_output_line,
                line_no,
                line_text,
                match_span: Some(matched.chars),
                source_bytes,
                matched_bytes: Some(matched_bytes),
                preview_match,
                command_preview,
            });
            if matcher.one_per_block {
                // Skip the remaining lines entirely. Post-filtering hits
                // would wrongly let one verbose block consume all 500 slots.
                break;
            }
        }
    }
    keep_searching().then_some(results)
}

/// Scrollbar-track fractions (0.0 = top of the buffer, approaching 1.0 at the
/// bottom) for failed-zone markers: each zone's first absolute row over the
/// total buffer rows (scrollback + grid). Zones are absolute rows so this is
/// exact, not an approximation.
pub fn marker_fractions(rows: &[usize], total_rows: usize) -> Vec<f32> {
    if total_rows == 0 {
        return Vec::new();
    }
    rows.iter()
        .map(|&row| (row as f32 / total_rows as f32).clamp(0.0, 1.0))
        .collect()
}

/// True when the last `needed` cells of a row are blank, so the right-aligned
/// badge can be painted there without covering any text.
pub fn badge_fits(
    row: impl ExactSizeIterator<Item = char> + DoubleEndedIterator,
    needed: usize,
) -> bool {
    needed <= row.len() && row.rev().take(needed).all(|ch| ch == ' ' || ch == '\0')
}

/// How far down a running card the live badge may be anchored when the card's
/// own top row is scrolled off or already full. Kept short on purpose: the
/// chip belongs on the card's top edge, where finished-block badges sit, and a
/// long search would let it wander down the screen — and jump line to line —
/// while output streams.
pub const BADGE_ANCHOR_WINDOW: usize = 3;

/// Identity of the first eligible row whose blank tail fits, searching at
/// most [`BADGE_ANCHOR_WINDOW`] rows in top-to-bottom order. Callers borrow
/// their existing cells; fitting never requires a copied character grid.
pub fn first_fitting_badge_row(
    rows: impl IntoIterator<Item = usize>,
    mut fits: impl FnMut(usize) -> bool,
) -> Option<usize> {
    rows.into_iter()
        .take(BADGE_ANCHOR_WINDOW)
        .find(|&row| fits(row))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_preview_preserves_scalar_boundaries_and_exact_limits() {
        assert_eq!(clipped("", 0), "");
        assert_eq!(clipped("a", 0), "…");
        assert_eq!(clipped("界", 1), "界");
        assert_eq!(clipped("界🙂", 1), "…");
        assert_eq!(clipped("界🙂a", 2), "界…");
        assert_eq!(clipped("界🙂a", 3), "界🙂a");
        assert_eq!(clipped("界🙂a", usize::MAX), "界🙂a");
        let long = "界".repeat(BLOCK_SEARCH_SOURCE_MAX_BYTES / 3);
        let preview = clipped(&long, BLOCK_SEARCH_LINE_CHARS);
        assert_eq!(
            preview,
            format!("{}…", "界".repeat(BLOCK_SEARCH_LINE_CHARS - 1))
        );
    }

    #[test]
    fn lifecycle_api_reexports_core_semantics_and_keeps_stable_schema_names() {
        use BlockLifecycleHealth::{Degraded, Healthy, Incomplete, Recovered};
        use CompletionProvenance::{BoundaryInferred, JournalRecovered, ShellReported, Unknown};

        let shared = jterm_core::block_contract::CompletionProvenance::ShellReported;
        assert_eq!(assess_lifecycle(true, shared), Healthy);
        assert_eq!(ShellReported.schema_name(), "shell_reported");
        assert_eq!(JournalRecovered.schema_name(), "journal_recovered");
        assert_eq!(BoundaryInferred.schema_name(), "boundary_inferred");
        assert_eq!(Unknown.schema_name(), "unknown");
        assert_eq!(Healthy.schema_name(), "healthy");
        assert_eq!(Recovered.schema_name(), "recovered");
        assert_eq!(Degraded.schema_name(), "degraded");
        assert_eq!(Incomplete.schema_name(), "incomplete");
        assert_eq!(
            completion_provenance_schema_name(ShellReported),
            ShellReported.schema_name()
        );
        assert_eq!(lifecycle_health_schema_name(Healthy), Healthy.schema_name());

        assert_eq!(classify(Some("false"), None), BlockOutcome::Unknown);
        assert_eq!(
            badge_text_with_lifecycle(BlockOutcome::Unknown, None, true, BoundaryInferred,)
                .as_deref(),
            Some("? exit:? · inferred")
        );
        assert_eq!(
            badge_text_with_lifecycle(BlockOutcome::Background, None, false, BoundaryInferred,)
                .as_deref(),
            Some("↻ Background")
        );
    }

    #[test]
    fn classification_never_promotes_a_missing_exit_to_success() {
        assert_eq!(classify(Some("ls"), Some(0)), BlockOutcome::Success);
        assert_eq!(classify(Some("ls"), Some(2)), BlockOutcome::Failed(2));
        assert_eq!(classify(Some("ls"), None), BlockOutcome::Unknown);
        // Empty or absent command is background regardless of any exit code.
        assert_eq!(classify(None, Some(0)), BlockOutcome::Background);
        assert_eq!(classify(Some(""), Some(1)), BlockOutcome::Background);
        assert_eq!(classify(Some("   "), None), BlockOutcome::Background);
        assert_eq!(
            classify(None, Some(127)),
            BlockOutcome::Background,
            "a raw non-zero status cannot turn background output into a failure"
        );
    }

    #[test]
    fn duration_format_pins_the_family_contract() {
        assert_eq!(format_duration(743), "743ms");
        assert_eq!(format_duration(999), "999ms");
        assert_eq!(format_duration(1_000), "1.0s");
        assert_eq!(format_duration(12_300), "12.3s");
        assert_eq!(format_duration(59_999), "60.0s");
        assert_eq!(format_duration(60_000), "1m");
        assert_eq!(format_duration(92_000), "1m32s");
        assert_eq!(format_duration(3_600_000), "1h");
        assert_eq!(format_duration(2 * 3_600_000 + 5 * 60_000), "2h05m");
    }

    #[test]
    fn badge_text_covers_all_outcomes() {
        assert_eq!(
            badge_text(BlockOutcome::Success, Some(1_200)).as_deref(),
            Some("✓ 1.2s")
        );
        assert_eq!(
            badge_text(BlockOutcome::Success, None).as_deref(),
            Some("✓")
        );
        assert_eq!(
            badge_text(BlockOutcome::Failed(130), Some(2_300)).as_deref(),
            Some("✗ exit:130 SIGINT · 2.3s")
        );
        assert_eq!(
            badge_text(BlockOutcome::Failed(1), None).as_deref(),
            Some("✗ exit:1")
        );
        // Unknown shows no exit number at all — nothing was reported.
        assert_eq!(
            badge_text(BlockOutcome::Unknown, Some(500)).as_deref(),
            Some("? exit:?")
        );
        assert_eq!(
            badge_text(BlockOutcome::Background, Some(500)).as_deref(),
            Some("↻ Background")
        );
    }

    #[test]
    fn running_badge_is_compact_and_never_looks_completed() {
        assert_eq!(running_badge_text(0), "▶ 0ms");
        assert_eq!(running_badge_text(1_250), "▶ 1.2s");
        assert_eq!(running_badge_text(92_000), "▶ 1m32s");
        assert!(!running_badge_text(1_250).contains('✓'));
        assert!(!running_badge_text(1_250).contains('✗'));
    }

    #[test]
    fn spans_end_at_the_next_prompt_and_the_live_boundary() {
        assert_eq!(spans(&[10, 20, 35], 50), vec![(10, 20), (20, 35), (35, 50)]);
        // A single block is closed by the live boundary alone.
        assert_eq!(spans(&[7], 9), vec![(7, 9)]);
        assert_eq!(spans(&[], 9), Vec::<(usize, usize)>::new());
        // A boundary that never precedes its start (clamped, not panicking).
        assert_eq!(spans(&[5], 3), vec![(5, 5)]);
    }

    #[test]
    fn finished_header_hit_covers_wrapped_command_and_stops_at_same_row_output() {
        // A wrapped command occupies all rows before output and only the first
        // five cells of the physical row where output begins.
        assert_eq!(
            finished_header_end_col(true, 10, Some(13), 5, 10),
            usize::MAX
        );
        assert_eq!(
            finished_header_end_col(true, 10, Some(13), 5, 12),
            usize::MAX
        );
        assert_eq!(finished_header_end_col(true, 10, Some(13), 5, 13), 5);
        assert_eq!(finished_header_end_col(true, 10, Some(13), 5, 14), 0);
        assert_eq!(finished_header_end_col(true, 10, Some(10), 7, 10), 7);

        // No-output commands remain header-selectable throughout their card;
        // background output retains just its first-row header target.
        assert_eq!(finished_header_end_col(true, 10, None, 0, 14), usize::MAX);
        assert_eq!(
            finished_header_end_col(false, 10, Some(10), 0, 10),
            usize::MAX
        );
        assert_eq!(finished_header_end_col(false, 10, Some(10), 0, 11), 0);
    }

    #[test]
    fn active_span_is_six_rows_grows_with_cursor_and_preserves_clip_edges() {
        assert_eq!(
            visible_active_span(10, 10, 100, 0, 30),
            Some(VisibleActiveSpan {
                start: 10,
                end: 16,
                real_top: true,
                real_bottom: true,
            })
        );
        assert_eq!(
            visible_active_span(10, 20, 100, 0, 30),
            Some(VisibleActiveSpan {
                start: 10,
                end: 21,
                real_top: true,
                real_bottom: true,
            })
        );

        // Neither viewport boundary is allowed to masquerade as a card edge.
        assert_eq!(
            visible_active_span(10, 10, 100, 12, 15),
            Some(VisibleActiveSpan {
                start: 12,
                end: 15,
                real_top: false,
                real_bottom: false,
            })
        );
        assert_eq!(
            visible_active_span(10, 10, 100, 12, 30),
            Some(VisibleActiveSpan {
                start: 12,
                end: 16,
                real_top: false,
                real_bottom: true,
            })
        );

        // Near the terminal bottom the existing grid is the hard limit; no
        // synthetic rows are introduced to satisfy the visual minimum.
        assert_eq!(
            visible_active_span(97, 97, 100, 90, 100),
            Some(VisibleActiveSpan {
                start: 97,
                end: 100,
                real_top: true,
                real_bottom: true,
            })
        );
        assert_eq!(visible_active_span(10, 10, 100, 30, 40), None);
    }

    #[test]
    fn markdown_fence_always_outruns_the_body() {
        assert_eq!(markdown_fence("plain text"), "```");
        assert_eq!(markdown_fence(""), "```");
        // A body containing a three-backtick run gets a four-backtick fence.
        assert_eq!(markdown_fence("code ``` inside"), "````");
        assert_eq!(markdown_fence("````"), "`````");
        // Runs reset on non-backtick characters; two short runs stay at 3.
        assert_eq!(markdown_fence("`` a ``"), "```");
    }

    #[test]
    fn block_copy_text_follows_the_anvil_clipboard_rule() {
        assert_eq!(
            block_copy_text(Some("echo ok"), Some("ok")).as_deref(),
            Some("echo ok\nok")
        );
        // Blank/absent output: the bare command, NO trailing newline.
        assert_eq!(block_copy_text(Some("true"), None).as_deref(), Some("true"));
        assert_eq!(
            block_copy_text(Some("true"), Some("   \n")).as_deref(),
            Some("true")
        );
        // Background zones (no command) copy output alone.
        assert_eq!(
            block_copy_text(None, Some("worker done")).as_deref(),
            Some("worker done")
        );
        // Nothing on either side: nothing to copy (caller toasts).
        assert_eq!(block_copy_text(None, None), None);
        assert_eq!(block_copy_text(Some("  "), Some("\n")), None);
    }

    #[test]
    fn selected_clipboard_copy_is_ordered_grouped_and_background_aware() {
        use ClipboardOutput::{Available, Empty};
        use SelectedClipboardMode::{Blocks, Commands, Outputs};

        let ids = [1, 2, 3, 4];
        let mut selection = BlockSelection::default();
        selection.select_all(&ids);
        let source = || {
            [
                (1, Some("first"), Available("one".to_string())),
                (2, None, Available("background".to_string())),
                (3, Some("third"), Empty),
                (4, Some("  "), Empty),
            ]
        };

        assert_eq!(
            selected_clipboard_text(source(), &selection, Commands, 1024),
            Ok(SelectedClipboard {
                text: "first\nthird".to_string(),
                block_count: 2,
            })
        );
        assert_eq!(
            selected_clipboard_text(source(), &selection, Outputs, 1024),
            Ok(SelectedClipboard {
                text: "one\n\nbackground".to_string(),
                block_count: 2,
            })
        );
        assert_eq!(
            selected_clipboard_text(source(), &selection, Blocks, 1024),
            Ok(SelectedClipboard {
                text: "first\none\n\nbackground\n\nthird".to_string(),
                block_count: 3,
            })
        );
    }

    #[test]
    fn selected_clipboard_copy_is_bounded_and_output_atomic() {
        use ClipboardOutput::{Available, Unavailable};
        use SelectedClipboardError::{OutputUnavailable, TooLarge, Unsafe};
        use SelectedClipboardMode::{Blocks, Commands, Outputs};

        let mut selection = BlockSelection::default();
        selection.select_all(&[1, 2]);
        let unavailable = || {
            [
                (1, Some("first"), Available("one".to_string())),
                (2, Some("second"), Unavailable),
            ]
        };
        assert_eq!(
            selected_clipboard_text(unavailable(), &selection, Outputs, 1024),
            Err(OutputUnavailable)
        );
        assert_eq!(
            selected_clipboard_text(unavailable(), &selection, Blocks, 1024),
            Err(OutputUnavailable)
        );
        // Copying commands does not depend on retained output.
        assert_eq!(
            selected_clipboard_text(unavailable(), &selection, Commands, 12),
            Ok(SelectedClipboard {
                text: "first\nsecond".to_string(),
                block_count: 2,
            })
        );
        assert_eq!(
            selected_clipboard_text(unavailable(), &selection, Commands, 11),
            Err(TooLarge)
        );
        assert_eq!(
            selected_clipboard_text(
                [(1, Some("git \u{202e}status"), Unavailable)],
                &selection,
                Commands,
                1024
            ),
            Err(Unsafe)
        );
        assert_eq!(
            selected_clipboard_text(
                [(1, Some("first"), Available("ok\u{202e}".to_string()))],
                &selection,
                Outputs,
                1024
            ),
            Err(Unsafe)
        );
    }

    #[test]
    fn selected_markdown_copy_is_ordered_separated_and_bounded() {
        let mut selection = BlockSelection::default();
        // Deliberately select out of insertion order: source/terminal order wins.
        selection.click(&[1, 2, 3], 2, true, true);
        selection.click(&[1, 2, 3], 1, true, true);
        let source = || {
            [
                (1, "## Command Block\n\nfirst\n".to_string()),
                (2, "## Command Block\n\nsecond\n".to_string()),
                (3, "ignored".to_string()),
            ]
        };

        assert_eq!(
            selected_markdown_text(source(), &selection, 1024),
            Ok(SelectedClipboard {
                text: "## Command Block\n\nfirst\n\n---\n\n## Command Block\n\nsecond\n"
                    .to_string(),
                block_count: 2,
            })
        );
        assert_eq!(
            selected_markdown_text(source(), &selection, 40),
            Err(SelectedClipboardError::TooLarge)
        );
        assert_eq!(
            selected_markdown_text(source(), &BlockSelection::default(), 1024),
            Err(SelectedClipboardError::Empty)
        );
        assert_eq!(
            selected_markdown_text(
                [(1, "## Command Block\n\nok\u{202e}".to_string())],
                &{
                    let mut selection = BlockSelection::default();
                    selection.select_all(&[1]);
                    selection
                },
                1024
            ),
            Err(SelectedClipboardError::Unsafe)
        );
    }

    #[test]
    fn timestamps_pin_fixed_offsets_including_day_rollover() {
        // date -u -d @1234567890 => Fri Feb 13 23:31:30 UTC 2009
        const EPOCH_MS: u64 = 1_234_567_890_123;
        // UTC itself renders as an explicit +00:00.
        assert_eq!(
            timestamp_at_offset(EPOCH_MS, 0),
            "2009-02-13 23:31:30 +00:00"
        );
        assert_eq!(clock_at_offset(EPOCH_MS, 0), "23:31:30");
        // +08:00 rolls the civil date forward past midnight.
        assert_eq!(
            timestamp_at_offset(EPOCH_MS, 8 * 3600),
            "2009-02-14 07:31:30 +08:00"
        );
        assert_eq!(clock_at_offset(EPOCH_MS, 8 * 3600), "07:31:30");
        // A negative half-hour offset (India-style granularity, west of UTC).
        assert_eq!(
            timestamp_at_offset(EPOCH_MS, -(5 * 3600 + 30 * 60)),
            "2009-02-13 18:01:30 -05:30"
        );
        assert_eq!(clock_at_offset(EPOCH_MS, -(5 * 3600 + 30 * 60)), "18:01:30");
        // A negative offset rolls the civil date BACKWARD across midnight.
        // date -u -d @1583020800 => Sun Mar  1 00:00:00 UTC 2020 (leap year).
        assert_eq!(
            timestamp_at_offset(1_583_020_800_000, -(5 * 3600 + 30 * 60)),
            "2020-02-29 18:30:00 -05:30"
        );
        // …and a positive one rolls epoch day zero forward.
        assert_eq!(
            timestamp_at_offset(0, 8 * 3600),
            "1970-01-01 08:00:00 +08:00"
        );
    }

    #[test]
    fn compact_timestamp_is_filename_safe_and_uses_the_same_offset() {
        assert_eq!(compact_timestamp_at_offset(0, 8 * 3600), "19700101-080000");
        assert_eq!(
            compact_timestamp_at_offset(0, -5 * 3600 - 30 * 60),
            "19691231-183000"
        );
    }

    #[test]
    fn markdown_export_pins_the_family_shape() {
        let markdown = markdown_export(&MarkdownBlock {
            command: Some("sleep 99"),
            output: "^C",
            output_truncated: false,
            exit_code: Some(130),
            duration_ms: Some(2_300),
            finished_at_ms: Some(1_234_567_890_123),
            tz_offset_secs: 8 * 3600,
            cwd: Some("/home/user/project"),
        });
        assert_eq!(
            markdown,
            "## Command Block\n\
             \n\
             - Exit: 130 SIGINT\n\
             - Duration: 2.3s\n\
             - Finished: 2009-02-14 07:31:30 +08:00\n\
             - Cwd: `/home/user/project`\n\
             \n\
             Command:\n\
             \n\
             ```\n\
             sleep 99\n\
             ```\n\
             \n\
             Output:\n\
             \n\
             ```\n\
             ^C\n\
             ```\n"
        );
    }

    #[test]
    fn markdown_export_collapses_an_empty_output_to_an_empty_fence_pair() {
        // Empty body → `{fence}\n{fence}`, never a fenced blank line
        // (ember's `fenced` rule, pinned as the whole document).
        let markdown = markdown_export(&MarkdownBlock {
            command: Some("true"),
            output: "",
            output_truncated: false,
            exit_code: Some(0),
            duration_ms: None,
            finished_at_ms: None,
            tz_offset_secs: 0,
            cwd: None,
        });
        assert_eq!(
            markdown,
            "## Command Block\n\
             \n\
             - Exit: 0\n\
             \n\
             Command:\n\
             \n\
             ```\n\
             true\n\
             ```\n\
             \n\
             Output:\n\
             \n\
             ```\n\
             ```\n"
        );
    }

    #[test]
    fn markdown_export_strips_at_most_one_trailing_newline_before_fencing() {
        let block = |output: &'static str| MarkdownBlock {
            command: Some("ls"),
            output,
            output_truncated: false,
            exit_code: Some(0),
            duration_ms: None,
            finished_at_ms: None,
            tz_offset_secs: 0,
            cwd: None,
        };
        // One trailing newline is normalized away (no doubled blank line)…
        assert!(markdown_export(&block("hi\n")).contains("Output:\n\n```\nhi\n```\n"));
        // …but only one: a genuinely blank last line survives.
        assert!(markdown_export(&block("hi\n\n")).contains("Output:\n\n```\nhi\n\n```\n"));
        // A body that is exactly one newline collapses to the empty pair.
        assert!(markdown_export(&block("\n")).contains("Output:\n\n```\n```\n"));
        // The same normalization applies to the Command body.
        let markdown = markdown_export(&MarkdownBlock {
            command: Some("ls\n"),
            ..block("ok")
        });
        assert!(markdown.contains("Command:\n\n```\nls\n```\n"));
    }

    #[test]
    fn markdown_export_notes_truncated_output_after_cwd() {
        let block = |truncated: bool| MarkdownBlock {
            command: Some("yes"),
            output: "y\ny",
            output_truncated: truncated,
            exit_code: Some(0),
            duration_ms: None,
            finished_at_ms: None,
            tz_offset_secs: 0,
            cwd: Some("/srv"),
        };
        let markdown = markdown_export(&block(true));
        assert!(markdown.contains("- Cwd: `/srv`\n- Note: output truncated\n\nCommand:"));
        // The note is absent when nothing was cut.
        assert!(!markdown_export(&block(false)).contains("- Note: output truncated"));
    }

    #[test]
    fn markdown_export_keeps_untrusted_cwd_syntax_inert_and_omits_bidi() {
        let render = |cwd| {
            markdown_export(&MarkdownBlock {
                command: Some("pwd"),
                output: "",
                output_truncated: false,
                exit_code: Some(0),
                duration_ms: None,
                finished_at_ms: None,
                tz_offset_secs: 0,
                cwd: Some(cwd),
            })
        };

        let html = render("<img src=https://example.invalid/pixel>");
        assert!(html.contains("- Cwd: `<img src=https://example.invalid/pixel>`\n"));
        assert!(!html.contains("- Cwd: <img"));

        let image = render("![](https://example.invalid/pixel)");
        assert!(image.contains("- Cwd: `![](https://example.invalid/pixel)`\n"));
        assert!(!image.contains("- Cwd: ![]("));

        let backticks = render("/tmp/`project`");
        assert!(backticks.contains("- Cwd: `` /tmp/`project` ``\n"));

        let bidi = render("/safe/\u{202e}gpj.exe");
        assert!(bidi.contains("- Cwd: `[unsafe path omitted]`\n"));
        assert!(!bidi.contains('\u{202e}'));
    }

    #[test]
    fn markdown_export_states_retention_and_lifecycle_gaps() {
        let block = MarkdownBlock {
            command: Some("very-long-command"),
            output: "",
            output_truncated: false,
            exit_code: None,
            duration_ms: None,
            finished_at_ms: None,
            tz_offset_secs: 0,
            cwd: None,
        };
        let markdown = markdown_export_with_state(&block, true, true, false);
        assert!(markdown.contains("- Note: output unavailable (snapshot and scrollback evicted)\n"));
        assert!(markdown.contains("- Note: command truncated or unavailable\n"));
        assert!(markdown.contains("- Completion: inferred at next shell boundary\n"));
        assert!(!markdown.contains("- Note: output truncated\n"));
    }

    #[test]
    fn markdown_export_omits_unknown_metadata_lines() {
        let markdown = markdown_export(&MarkdownBlock {
            command: Some("true"),
            output: "",
            output_truncated: false,
            exit_code: None,
            duration_ms: None,
            finished_at_ms: None,
            tz_offset_secs: 0,
            cwd: None,
        });
        assert!(markdown.contains("- Exit: not reported\n"));
        assert!(!markdown.contains("- Duration:"));
        assert!(!markdown.contains("- Finished:"));
        assert!(!markdown.contains("- Cwd:"));
        assert!(!markdown.contains("- Note:"));
    }

    #[test]
    fn markdown_export_background_zone_has_no_command_section_or_exit_line() {
        let markdown = markdown_export_with_state(
            &MarkdownBlock {
                command: None,
                output: "stray output",
                output_truncated: false,
                exit_code: Some(1),
                duration_ms: Some(500),
                finished_at_ms: None,
                tz_offset_secs: 0,
                cwd: None,
            },
            false,
            false,
            false,
        );
        assert_eq!(
            markdown,
            "## Command Block\n\
             \n\
             - Duration: 500ms\n\
             \n\
             Output:\n\
             \n\
             ```\n\
             stray output\n\
             ```\n"
        );
    }

    #[test]
    fn markdown_export_widens_fences_around_backtick_heavy_output() {
        let markdown = markdown_export(&MarkdownBlock {
            command: Some("cat README.md"),
            output: "```rust\nfn main() {}\n```",
            output_truncated: false,
            exit_code: Some(0),
            duration_ms: None,
            finished_at_ms: None,
            tz_offset_secs: 0,
            cwd: None,
        });
        // The output body contains ``` so its fence must be ```` — and the
        // command's fence stays at three (independent bodies, independent
        // fences).
        assert!(markdown.contains("Output:\n\n````\n```rust\nfn main() {}\n```\n````\n"));
        assert!(markdown.contains("Command:\n\n```\ncat README.md\n```\n"));
    }

    #[test]
    fn selection_navigation_orders_clamps_clears_and_passes_through() {
        use SelectionNavigation::{Clear, Passthrough, Select};

        let ids = [10, 20, 30];
        // Ctrl+Up enters selection at the newest block; Ctrl+Down retains its
        // ordinary scroll behavior until a live selection exists.
        assert_eq!(selection_navigation(&ids, None, true), Select(30));
        assert_eq!(selection_navigation(&ids, None, false), Passthrough);
        assert_eq!(selection_navigation(&ids, Some(999), true), Select(30));
        assert_eq!(selection_navigation(&ids, Some(999), false), Passthrough);
        // Stepping moves one zone at a time.
        assert_eq!(selection_navigation(&ids, Some(30), true), Select(20));
        assert_eq!(selection_navigation(&ids, Some(20), true), Select(10));
        assert_eq!(selection_navigation(&ids, Some(10), false), Select(20));
        // Up clamps and consumes at the oldest edge; Down past newest clears.
        assert_eq!(selection_navigation(&ids, Some(10), true), Select(10));
        assert_eq!(selection_navigation(&ids, Some(30), false), Clear);
        // No zones at all: nothing to select.
        assert_eq!(selection_navigation(&[], None, true), Passthrough);
        assert_eq!(selection_navigation(&[], Some(1), false), Passthrough);

        // A whole range at the newest edge contracts to one active block
        // before the following newer step exits selection mode.
        assert_eq!(
            selection_navigation_with_count(&ids, Some(30), 3, false),
            Select(30)
        );
        assert_eq!(
            selection_navigation_with_count(&ids, Some(30), 1, false),
            Clear
        );
    }

    #[test]
    fn block_bookmarks_toggle_clear_and_retain_only_live_ids() {
        let mut bookmarks = BlockBookmarks::default();
        assert!(bookmarks.is_empty());
        assert_eq!(bookmarks.len(), 0);

        assert!(bookmarks.toggle(10));
        assert!(bookmarks.toggle(20));
        assert!(bookmarks.contains(10));
        assert!(bookmarks.contains(20));
        assert_eq!(bookmarks.len(), 2);

        assert!(!bookmarks.toggle(20));
        assert!(!bookmarks.contains(20));
        assert_eq!(bookmarks.len(), 1);

        assert!(bookmarks.toggle(999));
        assert!(bookmarks.retain(&[10, 20, 30]));
        assert!(bookmarks.contains(10));
        assert!(!bookmarks.contains(999));
        assert_eq!(bookmarks.len(), 1);

        assert!(!bookmarks.retain(&[]));
        assert!(bookmarks.is_empty());
        assert!(bookmarks.toggle(30));
        bookmarks.clear();
        assert!(bookmarks.is_empty());
    }

    #[test]
    fn block_bookmark_neighbors_step_wrap_and_remove_stale_ids() {
        let ids = [10, 20, 30, 40, 50];
        let mut bookmarks = BlockBookmarks::default();
        assert!(bookmarks.toggle(20));
        assert!(bookmarks.toggle(40));
        assert!(bookmarks.toggle(999));

        // No current block (or a dangling one) enters from the requested edge.
        assert_eq!(bookmarks.neighbor(&ids, None, true), Some(40));
        assert!(!bookmarks.contains(999));
        assert_eq!(bookmarks.len(), 2);
        assert_eq!(bookmarks.neighbor(&ids, None, false), Some(20));
        assert_eq!(bookmarks.neighbor(&ids, Some(999), true), Some(40));
        assert_eq!(bookmarks.neighbor(&ids, Some(999), false), Some(20));

        // A bookmarked or ordinary current block steps to the nearest mark.
        assert_eq!(bookmarks.neighbor(&ids, Some(40), true), Some(20));
        assert_eq!(bookmarks.neighbor(&ids, Some(20), false), Some(40));
        assert_eq!(bookmarks.neighbor(&ids, Some(30), true), Some(20));
        assert_eq!(bookmarks.neighbor(&ids, Some(30), false), Some(40));

        // Both ends wrap to the far bookmark.
        assert_eq!(bookmarks.neighbor(&ids, Some(20), true), Some(40));
        assert_eq!(bookmarks.neighbor(&ids, Some(40), false), Some(20));
        assert_eq!(bookmarks.neighbor(&ids, Some(10), true), Some(40));
        assert_eq!(bookmarks.neighbor(&ids, Some(50), false), Some(20));

        // One bookmark loops to itself; no live bookmarks produce no target.
        assert!(!bookmarks.toggle(40));
        assert_eq!(bookmarks.neighbor(&ids, Some(20), true), Some(20));
        assert_eq!(bookmarks.neighbor(&ids, Some(20), false), Some(20));
        assert_eq!(bookmarks.neighbor(&[], Some(20), true), None);
        assert!(bookmarks.is_empty());
    }

    #[test]
    fn block_selection_clicks_toggle_and_select_inclusive_ranges() {
        let ids = [10, 20, 30, 40];
        let mut selection = BlockSelection::default();

        selection.click(&ids, 20, false, false);
        assert_eq!(selection.active(), Some(20));
        assert!(selection.contains(20));
        assert_eq!(selection.len(), 1);

        selection.click(&ids, 40, true, true);
        assert_eq!(selection.active(), Some(40));
        assert!(selection.contains(20));
        assert!(selection.contains(40));
        assert_eq!(selection.len(), 2);

        // Ctrl toggling the active edge off falls back to the newest selected
        // id still present in terminal order.
        selection.click(&ids, 40, true, true);
        assert_eq!(selection.active(), Some(20));
        assert_eq!(selection.len(), 1);

        // A fresh plain click fixes the anchor; Shift selects both endpoints
        // and everything between, in either direction.
        selection.click(&ids, 40, false, false);
        selection.click(&ids, 20, false, true);
        assert_eq!(selection.active(), Some(20));
        assert!(selection.contains(20));
        assert!(selection.contains(30));
        assert!(selection.contains(40));
        assert_eq!(selection.len(), 3);

        // Ctrl+Shift is the cross-card toggle gesture; Shift alone owns range.
        selection.click(&ids, 10, false, false);
        selection.click(&ids, 30, false, true);
        assert_eq!(selection.active(), Some(30));
        assert!(selection.contains(10));
        assert!(selection.contains(20));
        assert!(selection.contains(30));
        assert_eq!(selection.len(), 3);

        selection.click(&ids, 20, true, true);
        assert!(!selection.contains(20));
        assert!(selection.contains(10));
        assert!(selection.contains(30));
        assert_eq!(selection.active(), Some(30));

        // Ctrl alone on a header is a replace, not the toggle chord.
        selection.click(&ids, 40, true, false);
        assert_eq!(selection.active(), Some(40));
        assert_eq!(selection.len(), 1);
    }

    #[test]
    fn ctrl_toggle_clears_a_stale_only_remainder() {
        let mut selection = BlockSelection::default();
        selection.click(&[10, 20], 10, false, false);

        // Simulate a missed reconciliation after 10 was evicted, then add and
        // remove a live id. The stale id must not leave an invisible selection.
        selection.click(&[20, 30], 30, true, true);
        selection.click(&[20, 30], 30, true, true);
        assert!(selection.is_empty());
        assert_eq!(selection.active(), None);
    }

    #[test]
    fn context_activation_preserves_selected_range_and_resets_anchor() {
        let ids = [10, 20, 30, 40];
        let mut selection = BlockSelection::default();
        selection.click(&ids, 10, false, false);
        selection.click(&ids, 30, false, true);

        selection.activate(&ids, 20);
        assert_eq!(selection.active(), Some(20));
        assert_eq!(selection.len(), 3);
        assert!(selection.contains(10));
        assert!(selection.contains(20));
        assert!(selection.contains(30));

        // A subsequent Shift gesture starts from the context-clicked card.
        selection.click(&ids, 40, false, true);
        assert_eq!(selection.active(), Some(40));
        assert!(!selection.contains(10));
        assert!(selection.contains(20));
        assert!(selection.contains(30));
        assert!(selection.contains(40));

        // Context-clicking an unselected card collapses to that stable target.
        selection.activate(&ids, 10);
        assert_eq!(selection.active(), Some(10));
        assert_eq!(selection.len(), 1);
    }

    #[test]
    fn select_all_and_shift_steps_preserve_anchor_while_contracting() {
        let ids = [10, 20, 30, 40];
        let mut selection = BlockSelection::default();
        selection.select_all(&ids);
        assert_eq!(selection.active(), Some(40));
        assert_eq!(selection.len(), 4);

        assert_eq!(selection.extend_step(&ids, true), Some(30));
        assert_eq!(selection.active(), Some(30));
        assert_eq!(selection.len(), 3);
        assert!(!selection.contains(40));

        assert_eq!(selection.extend_step(&ids, false), Some(40));
        assert_eq!(selection.len(), 4);
        assert_eq!(selection.extend_step(&ids, false), None);
    }

    #[test]
    fn retaining_live_ids_repairs_or_clears_selection_edges() {
        let ids = [10, 20, 30];
        let mut selection = BlockSelection::default();
        selection.select_all(&ids);
        assert!(selection.retain(&[10, 20]));
        assert_eq!(selection.active(), Some(20));
        assert_eq!(selection.len(), 2);

        // Callers deciding whether block mode owns the next key can use the
        // return value directly; an asynchronously evicted stale-only
        // selection must look empty before key routing.
        assert!(!selection.retain(&[]));
        assert!(selection.is_empty());
        assert_eq!(selection.active(), None);
    }

    #[test]
    fn selected_commands_are_ordered_bounded_and_atomic() {
        let ids = [1, 2, 3, 4];
        let mut selection = BlockSelection::default();
        selection.select_all(&ids);
        let zones = [
            (1, Some("first"), false),
            (2, None, false),
            (3, Some("third"), false),
            (4, Some("  "), false),
        ];
        assert_eq!(
            selected_commands(zones, &selection, 256),
            Ok(SelectedCommands {
                text: "first\nthird".to_string(),
                // The selected background and whitespace-only blocks do not
                // contribute to either the payload or its success count.
                block_count: 2,
            })
        );

        assert_eq!(
            selected_commands(
                [(1, Some("first"), false), (3, Some("third"), true)],
                &selection,
                256
            ),
            Err(SelectedCommandsError::Truncated)
        );
        assert_eq!(
            selected_commands(
                [(1, Some("first"), false), (3, Some("third"), false)],
                &selection,
                8
            ),
            Err(SelectedCommandsError::TooLarge)
        );
        assert_eq!(
            selected_commands(
                [
                    (1, Some("first"), false),
                    (3, Some("git \u{202e}status"), false)
                ],
                &selection,
                256
            ),
            Err(SelectedCommandsError::Unsafe)
        );

        selection.clear();
        assert_eq!(
            selected_commands(zones, &selection, 256),
            Err(SelectedCommandsError::Empty)
        );
    }

    #[test]
    fn selected_commands_reject_missing_or_blank_truncated_members_atomically() {
        let mut selection = BlockSelection::default();
        selection.select_all(&[1, 2]);
        for missing in [None, Some(""), Some("   ")] {
            assert_eq!(
                selected_commands(
                    [(1, Some("safe"), false), (2, missing, true)],
                    &selection,
                    256
                ),
                Err(SelectedCommandsError::Truncated),
                "incomplete selected member {missing:?} must not disappear"
            );
        }
        selection.select_all(&[1]);
        assert!(
            selected_commands([(1, Some("safe"), false), (2, None, true)], &selection, 256).is_ok()
        );
    }

    #[test]
    fn selected_commands_reject_missing_retained_identity() {
        let mut selection = BlockSelection::default();
        selection.select_all(&[1, 2]);
        assert_eq!(
            selected_commands([(1, Some("safe"), false)], &selection, 256),
            Err(SelectedCommandsError::Truncated)
        );
    }

    #[test]
    fn selected_commands_preserve_terminal_truncation_metadata() {
        let mut terminal = crate::terminal::TerminalState::new(80, 24);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07safe\r\n\x1b]133;C;cmdline_url=safe\x07ok\r\n\x1b]133;D;0\x07");
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07\r\n\x1b]133;C;cmd_truncated=1\x07lost command\r\n\x1b]133;D;0\x07");
        let incomplete = terminal.command_zones.back().unwrap();
        assert!(incomplete.command_truncated);
        assert!(incomplete
            .command
            .as_deref()
            .is_none_or(|s| s.trim().is_empty()));
        let mut selection = BlockSelection::default();
        selection.select_all(
            &terminal
                .command_zones
                .iter()
                .map(|z| z.id)
                .collect::<Vec<_>>(),
        );
        assert_eq!(
            selected_commands(
                terminal.command_zones.iter().map(|z| (
                    z.id,
                    z.command.as_deref(),
                    z.command_truncated
                )),
                &selection,
                256
            ),
            Err(SelectedCommandsError::Truncated)
        );
    }

    #[test]
    fn command_text_is_unsafe_rejects_spoofing_and_replacement() {
        assert!(!command_text_is_unsafe("git status"));
        assert!(command_text_is_unsafe("git \u{202e}status"));
        assert!(command_text_is_unsafe("git \u{fffd}status"));
        assert!(command_text_is_unsafe("git\nstatus"));
    }

    #[test]
    fn clipboard_multiline_is_unsafe_allows_newlines_and_rejects_spoofing() {
        assert!(!clipboard_multiline_is_unsafe("ok\nline\t2\r"));
        assert!(clipboard_multiline_is_unsafe("ok\u{202e}"));
        assert!(clipboard_multiline_is_unsafe("ok\u{fffd}"));
        assert!(clipboard_multiline_is_unsafe("ok\u{1b}"));
        assert!(!clipboard_multiline_is_unsafe("ok\nvisible"));
    }

    #[test]
    fn select_failed_neighbor_steps_only_over_failures() {
        // Oldest-first: 10 ok, 20 FAILED, 30 ok, 40 FAILED, 50 ok.
        let zones = [
            (10, false),
            (20, true),
            (30, false),
            (40, true),
            (50, false),
        ];
        // No selection (or a dangling id) enters from the requested edge.
        assert_eq!(select_failed_neighbor(&zones, None, true), Some(40));
        assert_eq!(select_failed_neighbor(&zones, None, false), Some(20));
        assert_eq!(select_failed_neighbor(&zones, Some(999), true), Some(40));
        assert_eq!(select_failed_neighbor(&zones, Some(999), false), Some(20));
        // From a failed selection: the nearest failed strictly beyond it.
        assert_eq!(select_failed_neighbor(&zones, Some(40), true), Some(20));
        assert_eq!(select_failed_neighbor(&zones, Some(20), false), Some(40));
        // From a NON-failed selection: same rule, skipping non-failures.
        assert_eq!(select_failed_neighbor(&zones, Some(30), true), Some(20));
        assert_eq!(select_failed_neighbor(&zones, Some(30), false), Some(40));
        assert_eq!(select_failed_neighbor(&zones, Some(50), true), Some(40));
        // Ends wrap to the far failed block; a non-failed selection beyond the
        // last failure wraps in the newer direction as well.
        assert_eq!(select_failed_neighbor(&zones, Some(20), true), Some(40));
        assert_eq!(select_failed_neighbor(&zones, Some(40), false), Some(20));
        assert_eq!(select_failed_neighbor(&zones, Some(50), false), Some(20));
        // No zones, or no failures at all: nothing to land on.
        assert_eq!(select_failed_neighbor(&[], None, true), None);
        assert_eq!(
            select_failed_neighbor(&[(1, false), (2, false)], None, false),
            None
        );
        assert_eq!(
            select_failed_neighbor(&[(1, false), (2, false)], Some(1), false),
            None
        );
    }

    fn source(zone_id: u64, command: Option<&str>, output: Option<&str>) -> CachedBlockSearchZone {
        CachedBlockSearchZone::new(zone_id, command, output.map(str::to_string))
    }

    #[test]
    fn cache_build_precomputes_lowercase_and_drops_blank_commands() {
        let zone = CachedBlockSearchZone::new(7, Some("Grep ERROR log"), Some("OK\nDone".into()));
        assert_eq!(zone.command.as_deref(), Some("Grep ERROR log"));
        assert_eq!(zone.command_lowercase.as_deref(), Some("grep error log"));
        assert_eq!(zone.output.as_deref(), Some("OK\nDone"));
        assert_eq!(zone.output_lowercase.as_deref(), Some("ok\ndone"));
        // A blank command normalizes to none (background zone), and a zone
        // without output caches none.
        let background = CachedBlockSearchZone::new(8, Some("  \t"), None);
        assert_eq!(background.command, None);
        assert_eq!(background.command_lowercase, None);
        assert_eq!(background.output, None);
        assert_eq!(background.output_lowercase, None);
    }

    #[test]
    fn block_search_metadata_browse_uses_real_text_and_honors_scope() {
        let zone = source(
            7,
            Some("\n  \t\nmake check"),
            Some("\n \t\nfirst output\nsecond output"),
        );

        let all = metadata_block_search_hit(&zone, BlockSearchScope::All).unwrap();
        assert!(!all.is_output_line);
        assert_eq!(all.line_no, 0);
        assert_eq!(all.line_text, "make check");

        let command = metadata_block_search_hit(&zone, BlockSearchScope::Command).unwrap();
        assert!(!command.is_output_line);
        assert_eq!(command.line_text, "make check");

        let output = metadata_block_search_hit(&zone, BlockSearchScope::Output).unwrap();
        assert!(output.is_output_line);
        assert_eq!(output.line_no, 3, "leading blank lines retain their rank");
        assert_eq!(output.line_text, "first output");
    }

    #[test]
    fn block_search_metadata_browse_background_rows_require_meaningful_output() {
        let background = source(8, None, Some("\n\t\nworker ready"));
        assert_eq!(
            classify(background.command.as_deref(), None),
            BlockOutcome::Background,
            "browse-row omission must not change background classification"
        );
        let all = metadata_block_search_hit(&background, BlockSearchScope::All).unwrap();
        assert!(all.is_output_line);
        assert_eq!(all.line_no, 3);
        assert_eq!(all.line_text, "worker ready");
        assert!(metadata_block_search_hit(&background, BlockSearchScope::Command).is_none());
        assert_eq!(
            metadata_block_search_hit(&background, BlockSearchScope::Output),
            Some(all)
        );

        for output in [None, Some(""), Some("\n  \t\n")] {
            let textless = source(9, None, output);
            for scope in [
                BlockSearchScope::All,
                BlockSearchScope::Command,
                BlockSearchScope::Output,
            ] {
                assert!(metadata_block_search_hit(&textless, scope).is_none());
            }
        }
    }

    #[test]
    fn browser_empty_query_lists_newest_blocks_and_preserves_scope_and_filter() {
        let cache = [
            source(1, Some("older"), Some("old output")),
            source(2, Some("newer"), Some("new output")),
            source(3, None, Some("\nbackground")),
            source(4, None, None),
        ];
        let run = |scope, include_background| {
            browse_or_search_blocks(
                &cache,
                "  ",
                BlockSearchOptions::default(),
                scope,
                |id| include_background || id != 3,
                || true,
            )
            .unwrap()
            .unwrap()
        };
        let all = run(BlockSearchScope::All, true);
        assert_eq!(
            all.hits.iter().map(|hit| hit.zone_id).collect::<Vec<_>>(),
            [3, 2, 1]
        );
        assert!(all.hits.iter().all(|hit| hit.match_span.is_none()));
        assert_eq!(all.hits[0].line_no, 2);
        assert_eq!(run(BlockSearchScope::Command, true).hits.len(), 2);
        let output = run(BlockSearchScope::Output, false);
        assert_eq!(output.hits.len(), 2);
        assert!(output.hits.iter().all(|hit| hit.is_output_line));
        assert_eq!(output.hits[0].line_text, "new output");
    }

    #[test]
    fn browser_cancel_discards_partial_results_even_during_nonmatching_output() {
        let output = format!("needle\n{}", "no match here\n".repeat(20_000));
        let cache = [source(1, Some("command"), Some(&output))];
        let mut checkpoints = 0;
        let result = browse_or_search_blocks(
            &cache,
            "needle",
            BlockSearchOptions {
                regex: true,
                ..Default::default()
            },
            BlockSearchScope::Output,
            |_| true,
            || {
                checkpoints += 1;
                checkpoints < 12
            },
        );
        assert!(
            result.is_none(),
            "the earlier hit must not escape a cancelled pass"
        );
        assert!(
            checkpoints <= 13,
            "unmatched lines must check cancellation too"
        );
        assert!(
            browse_or_search_blocks(
                &cache,
                "[",
                BlockSearchOptions {
                    regex: true,
                    ..Default::default()
                },
                BlockSearchScope::All,
                |_| true,
                || false,
            )
            .is_none(),
            "a cancelled query must not compile its regex"
        );
        let output = format!("{}later output", "\n".repeat(20_000));
        let cache = [source(1, Some("command"), Some(&output))];
        let mut checkpoints = 0;
        let result = browse_or_search_blocks(
            &cache,
            "",
            BlockSearchOptions::default(),
            BlockSearchScope::Output,
            |_| true,
            || {
                checkpoints += 1;
                checkpoints < 12
            },
        );
        assert!(
            result.is_none(),
            "blank-query output browsing is cancellable too"
        );
        assert!(
            checkpoints <= 13,
            "leading empty lines must check cancellation"
        );

        for scope in [BlockSearchScope::All, BlockSearchScope::Command] {
            let mut checkpoints = 0;
            let hit = metadata_block_search_hit_cancellable(&cache[0], scope, &mut || {
                checkpoints += 1;
                true
            })
            .unwrap();
            assert_eq!(hit.line_text, "command");
            assert_eq!(checkpoints, 1, "unused output must not be scanned");
        }
    }

    #[test]
    fn one_per_block_skips_noisy_output_before_the_cap_and_respects_scope() {
        let noisy = "noise\nerror: again\n".repeat(BLOCK_SEARCH_HIT_CAP + 1);
        let cache = [
            source(1, Some("make"), Some("ok\n旧 error")),
            source(2, Some("error hidden"), Some("error")),
            source(3, Some("report error"), Some(&noisy)),
        ];
        for (scope, expected, checkpoints) in [
            (BlockSearchScope::All, vec![(3, 0), (1, 2)], 7),
            (BlockSearchScope::Command, vec![(3, 0)], 5),
            (BlockSearchScope::Output, vec![(3, 2), (1, 2)], 9),
        ] {
            let mut polls = 0;
            let result = browse_or_search_blocks(
                &cache,
                "error",
                BlockSearchOptions {
                    one_per_block: true,
                    ..Default::default()
                },
                scope,
                |id| id != 2,
                || {
                    polls += 1;
                    true
                },
            )
            .unwrap()
            .unwrap();
            assert!(!result.capped);
            assert_eq!(
                result
                    .hits
                    .iter()
                    .map(|h| (h.zone_id, h.line_no))
                    .collect::<Vec<_>>(),
                expected
            );
            // Only the initial/final checks, three zones and the necessary
            // output lines. In particular don't visit the rest of the log.
            assert_eq!(polls, checkpoints);
        }
    }

    #[test]
    fn one_per_block_limits_distinct_blocks_and_preserves_cancellation() {
        let cache: Vec<_> = (0..=BLOCK_SEARCH_HIT_CAP)
            .map(|id| source(id as u64, None, Some("x\nx")))
            .collect();
        let options = BlockSearchOptions {
            one_per_block: true,
            ..Default::default()
        };
        for (input, capped) in [(&cache[..BLOCK_SEARCH_HIT_CAP], false), (&cache[..], true)] {
            let results = search_blocks_with_options(input, "x", options).unwrap();
            assert_eq!(results.hits.len(), BLOCK_SEARCH_HIT_CAP);
            assert_eq!(results.capped, capped);
            assert_eq!(results.hits.last().unwrap().zone_id, u64::from(capped));
        }
        let mut remaining = 10;
        assert!(browse_or_search_blocks(
            &cache,
            "x",
            options,
            BlockSearchScope::All,
            |_| true,
            || {
                remaining -= 1;
                remaining > 0
            }
        )
        .is_none());
    }

    #[test]
    fn whole_word_block_search_keeps_overlaps_unicode_and_regex_alternatives() {
        let cache = [source(
            1,
            None,
            Some("x---\ne\u{301} e\nerrors\nİa test\nA-a-A"),
        )];
        for case_sensitive in [true, false] {
            let options = BlockSearchOptions {
                case_sensitive,
                whole_word: true,
                ..Default::default()
            };
            for (query, line_no, span) in [
                ("--", 1, 2..4),
                ("e", 2, 3..4),
                ("test", 4, 3..7),
                ("a", 5, if case_sensitive { 2..3 } else { 0..1 }),
            ] {
                let result = search_blocks_with_options(&cache, query, options).unwrap();
                assert_eq!(result.hits.len(), 1, "{query}");
                assert_eq!(result.hits[0].line_no, line_no);
                assert_eq!(result.hits[0].match_span, Some(span));
            }
            let regex = BlockSearchOptions {
                regex: true,
                ..options
            };
            for query in ["err|errors", "(?x)err|errors # trailing comment"] {
                let result = search_blocks_with_options(&cache, query, regex).unwrap();
                assert_eq!(result.hits[0].match_span, Some(0..6));
            }
            assert!(search_blocks_with_options(&cache, "err)|(?:ors", regex).is_err());
        }
    }

    #[test]
    fn browser_worker_matches_the_existing_search_engine_for_all_controls() {
        let cache = [
            source(1, Some("Cargo TEST"), Some("Test\ntester\n雪 test")),
            source(2, Some("printf İ"), Some("i\u{307} next\nTEST")),
        ];
        for regex in [false, true] {
            for case_sensitive in [false, true] {
                for whole_word in [false, true] {
                    let options = BlockSearchOptions {
                        regex,
                        case_sensitive,
                        whole_word,
                        one_per_block: false,
                    };
                    for scope in [
                        BlockSearchScope::All,
                        BlockSearchScope::Command,
                        BlockSearchScope::Output,
                    ] {
                        let expected = search_blocks_with_options_filtered_in_scope(
                            &cache,
                            "test",
                            options,
                            scope,
                            |_| true,
                        );
                        let actual = browse_or_search_blocks(
                            &cache,
                            "test",
                            options,
                            scope,
                            |_| true,
                            || true,
                        );
                        assert_eq!(
                            actual,
                            Some(expected),
                            "options={options:?} scope={scope:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn browser_browsing_honors_the_result_cap_and_rejects_invalid_queries() {
        let cache: Vec<_> = (0..BLOCK_SEARCH_HIT_CAP + 20)
            .map(|id| source(id as u64, Some("command"), None))
            .collect();
        let result = browse_or_search_blocks(
            &cache,
            "",
            BlockSearchOptions::default(),
            BlockSearchScope::All,
            |_| true,
            || true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.hits.len(), BLOCK_SEARCH_HIT_CAP);
        assert!(result.capped);
        assert_eq!(result.hits[0].zone_id, (cache.len() - 1) as u64);
        let too_long = " ".repeat(BLOCK_SEARCH_QUERY_MAX_BYTES + 1);
        assert_eq!(
            browse_or_search_blocks(
                &cache,
                &too_long,
                BlockSearchOptions::default(),
                BlockSearchScope::All,
                |_| true,
                || true
            ),
            Some(Err(BlockSearchQueryError::TooLong))
        );
    }

    #[test]
    fn source_snapshot_is_lazy_bounded_and_keeps_newest_zones() {
        let extracted = std::cell::Cell::new(0usize);
        let chunk = 1 << 20;
        let sources = (1..=9u64).rev().map(|zone_id| {
            extracted.set(extracted.get() + 1);
            BlockSearchSource::new(zone_id, None, Some("x".repeat(chunk)))
        });
        let snapshot = bounded_block_search_sources(sources, BLOCK_SEARCH_SOURCE_MAX_BYTES);

        assert_eq!(snapshot.sources.len(), 7);
        assert_eq!(snapshot.sources[0].zone_id, 9);
        assert_eq!(snapshot.sources[6].zone_id, 3);
        assert_eq!(
            snapshot.resident_bytes,
            snapshot.sources.capacity() * std::mem::size_of::<BlockSearchSource>()
                + snapshot
                    .sources
                    .iter()
                    .map(BlockSearchSource::payload_bytes)
                    .sum::<usize>()
        );
        assert!(snapshot.resident_bytes <= BLOCK_SEARCH_SOURCE_MAX_BYTES);
        assert!(snapshot.older_not_indexed);
        // The first over-budget zone is the only discarded source extracted;
        // an arbitrarily long iterator is never drained after the cap.
        assert_eq!(extracted.get(), 8);
    }

    #[test]
    fn cache_builder_counts_lowercase_residency_and_drops_older_zones() {
        let sources = vec![
            BlockSearchSource::new(3, Some("NEWEST İ".into()), Some("RESULT İ".into())),
            BlockSearchSource::new(2, Some("middle".into()), Some("middle output".into())),
            BlockSearchSource::new(1, Some("oldest".into()), Some("old output".into())),
        ];
        let snapshot = BlockSearchSourceSnapshot {
            resident_bytes: sources.capacity() * std::mem::size_of::<BlockSearchSource>()
                + sources
                    .iter()
                    .map(BlockSearchSource::payload_bytes)
                    .sum::<usize>(),
            sources,
            older_not_indexed: false,
        };
        let newest = CachedBlockSearchZone::from_source(snapshot.sources[0].clone());
        let vec_bytes = snapshot.sources.len() * std::mem::size_of::<CachedBlockSearchZone>();
        let budget = vec_bytes + newest.payload_bytes();
        let build = build_block_search_cache(snapshot, budget);

        assert_eq!(build.zones.len(), 1);
        assert_eq!(build.zones[0].zone_id, 3);
        assert!(build.older_not_indexed);
        assert!(build.resident_bytes <= budget);
        assert_eq!(
            build.resident_bytes,
            build.zones.capacity() * std::mem::size_of::<CachedBlockSearchZone>()
                + build
                    .zones
                    .iter()
                    .map(CachedBlockSearchZone::payload_bytes)
                    .sum::<usize>()
        );
        assert_eq!(
            build.zones[0].command_lowercase.as_deref(),
            Some("newest i̇")
        );
    }

    #[test]
    fn cache_builder_restores_oldest_first_search_order() {
        let sources = vec![
            BlockSearchSource::new(3, Some("three".into()), None),
            BlockSearchSource::new(2, Some("two".into()), None),
            BlockSearchSource::new(1, Some("one".into()), None),
        ];
        let snapshot = BlockSearchSourceSnapshot {
            resident_bytes: sources.capacity() * std::mem::size_of::<BlockSearchSource>()
                + sources
                    .iter()
                    .map(BlockSearchSource::payload_bytes)
                    .sum::<usize>(),
            sources,
            older_not_indexed: false,
        };
        let build = build_block_search_cache(snapshot, BLOCK_SEARCH_CACHE_MAX_BYTES);
        assert_eq!(
            build
                .zones
                .iter()
                .map(|zone| zone.zone_id)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert!(!build.older_not_indexed);
        assert!(build.resident_bytes <= BLOCK_SEARCH_CACHE_MAX_BYTES);
    }

    #[test]
    fn search_blocks_matches_commands_and_output_lines_case_insensitively() {
        let sources = [
            source(1, Some("make test"), Some("ok\nError: boom\ndone")),
            source(2, Some("grep ERROR log"), Some("nothing here")),
        ];
        let results = search_blocks(&sources, "error");
        assert!(!results.capped);
        // Newest zone first; a zone's command hit precedes its output hits;
        // output line numbers are 1-based.
        assert_eq!(results.hits.len(), 2);
        assert_eq!(results.hits[0].zone_id, 2);
        assert!(!results.hits[0].is_output_line);
        assert_eq!(results.hits[0].line_no, 0);
        assert_eq!(results.hits[0].match_span, Some(5..10));
        assert_eq!(results.hits[0].line_text, "grep ERROR log");
        assert_eq!(results.hits[0].command_preview, "grep ERROR log");
        assert_eq!(results.hits[1].zone_id, 1);
        assert!(results.hits[1].is_output_line);
        assert_eq!(results.hits[1].line_no, 2);
        assert_eq!(results.hits[1].match_span, Some(0..5));
        assert_eq!(results.hits[1].line_text, "Error: boom");
        assert_eq!(results.hits[1].command_preview, "make test");
        // The query is folded too, and background zones search their output.
        let background = [source(7, None, Some("Worker READY"))];
        let hit = &search_blocks(&background, "ReAdY").hits[0];
        assert!(hit.is_output_line);
        assert_eq!(hit.line_no, 1);
        assert_eq!(hit.match_span, Some(7..12));
        assert_eq!(hit.command_preview, "");
    }

    #[test]
    fn search_blocks_blank_query_matches_nothing() {
        let sources = [source(1, Some("ls"), Some("file"))];
        assert!(search_blocks(&sources, "").hits.is_empty());
        assert!(search_blocks(&sources, "   ").hits.is_empty());
        assert!(search_blocks(&sources, "absent").hits.is_empty());
    }

    #[test]
    fn search_blocks_caps_at_500_hits_and_stops_early() {
        // One zone with 600 matching lines: the scan stops at the cap.
        let output = "match\n".repeat(600);
        let sources = [
            source(1, Some("old zone"), Some("match here too")),
            source(2, None, Some(&output)),
        ];
        let results = search_blocks(&sources, "match");
        assert_eq!(results.hits.len(), BLOCK_SEARCH_HIT_CAP);
        assert!(results.capped);
        // Newest-first means the capped scan never reached the older zone.
        assert!(results.hits.iter().all(|hit| hit.zone_id == 2));
        // Exactly at the cap: no false "capped" flag.
        let exact = "match\n".repeat(BLOCK_SEARCH_HIT_CAP);
        let sources = [source(3, None, Some(&exact))];
        let results = search_blocks(&sources, "match");
        assert_eq!(results.hits.len(), BLOCK_SEARCH_HIT_CAP);
        assert!(!results.capped);
    }

    #[test]
    fn filtered_search_excludes_zones_before_the_hit_cap_is_counted() {
        let cache: Vec<_> = (0..=BLOCK_SEARCH_HIT_CAP as u64)
            .map(|zone_id| CachedBlockSearchZone::new(zone_id, Some("match"), None))
            .collect();
        let results = search_blocks_filtered(&cache, "match", |zone_id| zone_id == 0);
        assert_eq!(results.hits.len(), 1);
        assert_eq!(results.hits[0].zone_id, 0);
        assert!(!results.capped);
    }

    #[test]
    fn search_blocks_clips_previews_with_an_ellipsis() {
        let long_line = format!("needle {}", "x".repeat(300));
        let long_command = format!("needle {}", "c".repeat(300));
        let sources = [source(1, Some(&long_command), Some(&long_line))];
        let results = search_blocks(&sources, "needle");
        let command_hit = &results.hits[0];
        assert_eq!(
            command_hit.line_text.chars().count(),
            BLOCK_SEARCH_LINE_CHARS
        );
        assert!(command_hit.line_text.ends_with('…'));
        assert_eq!(
            command_hit.command_preview.chars().count(),
            BLOCK_SEARCH_COMMAND_CHARS
        );
        assert!(command_hit.command_preview.ends_with('…'));
        let output_hit = &results.hits[1];
        assert_eq!(
            output_hit.line_text.chars().count(),
            BLOCK_SEARCH_LINE_CHARS
        );
        assert!(output_hit.line_text.ends_with('…'));
    }

    #[test]
    fn display_block_search_text_escapes_controls_and_visual_spoofing() {
        let shown = display_block_search_text("grep \u{1b}[31m\u{202e}needle");
        assert!(!shown.contains('\u{1b}'));
        assert!(!shown.contains('\u{202e}'));
        assert!(shown.contains("\\u{1B}") || shown.contains("\\u{202E}"));
        assert!(shown.starts_with("grep "));
        let context = display_block_search_text(&format!(
            "ls \u{202e}secret · failed in 12ms · {}",
            "p".repeat(400)
        ));
        assert!(!context.contains('\u{202e}'));
        assert!(
            context.contains("\\u{202E}") || context.contains('�') || !context.contains('\u{202e}')
        );
        assert!(context.starts_with("ls "));
    }

    #[test]
    fn hit_offsets_preserve_multiline_commands_and_repeated_crlf_output() {
        let command = "\nmake check\n界İY";
        let output = "\r\n界İY\r\n界İY\n";
        let zone = source(5, Some(command), Some(output));
        let browse = metadata_block_search_hit(&zone, BlockSearchScope::Command).unwrap();
        assert_eq!(browse.line_text, "make check");
        assert_eq!(browse.source_bytes, 0..command.len());
        assert!(browse.matched_bytes.is_none() && browse.preview_match.is_none());
        let row = metadata_block_search_hit(&zone, BlockSearchScope::Output).unwrap();
        assert_eq!(row.source_bytes, 2..8);
        assert!(row.matched_bytes.is_none() && row.preview_match.is_none());

        // Lowercase 'i' is only part of the expansion of the original 'İ'.
        let results = search_blocks(&[zone], "i");
        assert_eq!(results.hits.len(), 3);
        let cmd = &results.hits[0];
        assert_eq!(cmd.source_bytes, 0..command.len());
        assert_eq!(&command[cmd.matched_bytes.clone().unwrap()], "İ");
        for (hit, start) in results.hits[1..].iter().zip([2, 10]) {
            assert_eq!(hit.source_bytes, start..start + 6);
            assert_eq!(hit.matched_bytes, Some(start + 3..start + 5));
            assert_eq!(&output[hit.source_bytes.clone()], "界İY");
            assert_eq!(&hit.line_text[hit.preview_match.clone().unwrap()], "İ");
        }
    }

    #[test]
    fn clipped_match_highlights_only_the_visible_original_bytes() {
        let needle = "界".repeat(250);
        let line = format!("{}{}{}", "α".repeat(300), needle, "x".repeat(400));
        let cache = [source(7, None, Some(&line))];
        let results = search_blocks(&cache, &needle);
        let hit = &results.hits[0];
        assert_eq!(&line[hit.matched_bytes.clone().unwrap()], needle);
        let visible = &hit.line_text[hit.preview_match.clone().unwrap()];
        assert_eq!(visible, "界".repeat(BLOCK_SEARCH_LINE_CHARS - 2));
        assert_eq!(hit.line_text, format!("…{visible}…"));
    }

    #[test]
    fn zero_width_matches_have_an_absolute_position_without_a_highlight() {
        let cache = [source(1, None, Some("界\r\n\r\nlast"))];
        let results = search_blocks_with_options(
            &cache,
            "$",
            BlockSearchOptions {
                regex: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(results.hits.len(), 3);
        for (hit, end) in results.hits.iter().zip([3, 5, 11]) {
            assert_eq!(hit.matched_bytes, Some(end..end));
            assert!(hit.preview_match.is_none());
        }
    }

    #[test]
    fn search_preview_centers_a_match_beyond_the_long_line_prefix() {
        let line = format!("{}VISIBLE-NEEDLE{}", "x".repeat(300), "y".repeat(300));
        let cache = [CachedBlockSearchZone::new(7, None, Some(line))];
        let results = search_blocks(&cache, "visible-needle");
        let hit = &results.hits[0];
        assert_eq!(hit.match_span, Some(300..314));
        let preview = &hit.line_text;
        assert_eq!(
            &preview[hit.preview_match.clone().unwrap()],
            "VISIBLE-NEEDLE"
        );
        assert!(preview.contains("VISIBLE-NEEDLE"));
        assert!(preview.starts_with('…'));
        assert!(preview.ends_with('…'));
        assert!(preview.chars().count() <= BLOCK_SEARCH_LINE_CHARS);
    }

    #[test]
    fn search_match_span_maps_lowercase_expansion_back_to_original_chars() {
        // U+0130 lowercases to two scalars (`i` + combining dot). The cached
        // lowercase byte/char offsets therefore differ from the original, and
        // the multibyte prefix makes a raw byte offset wrong as well.
        let line = "界界İY tail";
        let cache = [CachedBlockSearchZone::new(9, None, Some(line.into()))];

        let expanded = search_blocks(&cache, "İY");
        assert_eq!(expanded.hits[0].match_span, Some(2..4));
        assert_eq!(expanded.hits[0].line_text, line);

        // A query matching only the first scalar of that expansion still
        // points at the one original character which produced it.
        let partial = search_blocks(&cache, "i");
        assert_eq!(partial.hits[0].match_span, Some(2..3));
        let full_expansion = search_blocks(&cache, "i\u{307}");
        assert_eq!(full_expansion.hits[0].match_span, Some(2..3));
    }

    #[test]
    fn search_options_support_case_sensitive_literal_and_bounded_regex() {
        let cache = [source(
            7,
            Some("Cargo TEST"),
            Some("error E42\nERROR e99\n界界İY"),
        )];

        let sensitive = search_blocks_with_options(
            &cache,
            "TEST",
            BlockSearchOptions {
                case_sensitive: true,
                regex: false,
                whole_word: false,
                one_per_block: false,
            },
        )
        .unwrap();
        assert_eq!(sensitive.hits.len(), 1);
        assert_eq!(sensitive.hits[0].match_span, Some(6..10));
        assert!(search_blocks_with_options(
            &cache,
            "test",
            BlockSearchOptions {
                case_sensitive: true,
                regex: false,
                whole_word: false,
                one_per_block: false,
            },
        )
        .unwrap()
        .hits
        .is_empty());

        let regex = search_blocks_with_options(
            &cache,
            r"error\s+e\d+",
            BlockSearchOptions {
                case_sensitive: false,
                regex: true,
                whole_word: false,
                one_per_block: false,
            },
        )
        .unwrap();
        assert_eq!(regex.hits.len(), 2);
        assert_eq!(regex.hits[0].match_span, Some(0..9));
        assert_eq!(regex.hits[1].match_span, Some(0..9));
    }

    #[test]
    fn whole_word_search_skips_partial_matches_and_keeps_unicode_boundaries() {
        let cache = [source(
            7,
            Some("contest test_testing (test)"),
            Some("测试\n测试版\n(测试)\nİx i"),
        )];
        let whole = BlockSearchOptions {
            whole_word: true,
            ..BlockSearchOptions::default()
        };

        let latin = search_blocks_with_options(&cache, "test", whole).unwrap();
        assert_eq!(latin.hits[0].match_span, Some(22..26));

        let unicode = search_blocks_with_options(&cache, "测试", whole).unwrap();
        assert_eq!(unicode.hits.len(), 2);
        assert_eq!(unicode.hits[0].line_no, 1);
        assert_eq!(unicode.hits[1].line_no, 3);

        let folded = search_blocks_with_options(&cache, "i", whole).unwrap();
        assert_eq!(folded.hits.len(), 1);
        assert_eq!(folded.hits[0].line_no, 4);
        assert_eq!(folded.hits[0].match_span, Some(3..4));

        let regex = search_blocks_with_options(
            &cache,
            "t.st",
            BlockSearchOptions {
                regex: true,
                whole_word: true,
                ..BlockSearchOptions::default()
            },
        )
        .unwrap();
        assert_eq!(regex.hits[0].match_span, Some(22..26));
    }

    #[test]
    fn command_scope_large_output_keeps_command_hits_uncapped() {
        let output = "界 🦀 needle\n".repeat(100_000);
        let cache = [source(7, Some("printf needle"), Some(&output))];
        for regex in [false, true] {
            let options = BlockSearchOptions {
                regex,
                ..BlockSearchOptions::default()
            };
            let command = search_blocks_with_options_filtered_in_scope(
                &cache,
                "needle",
                options,
                BlockSearchScope::Command,
                |_| true,
            )
            .unwrap();
            assert_eq!(command.hits.len(), 1);
            assert!(!command.capped);
            assert_eq!(command.hits[0].line_no, 0);
            assert_eq!(command.hits[0].match_span, Some(7..13));

            let output = search_blocks_with_options_filtered_in_scope(
                &cache,
                "needle",
                options,
                BlockSearchScope::Output,
                |_| true,
            )
            .unwrap();
            assert_eq!(output.hits.len(), BLOCK_SEARCH_HIT_CAP);
            assert!(output.capped);
            assert_eq!(output.hits[0].line_no, 1);
            assert_eq!(output.hits[0].match_span, Some(4..10));
            assert!(output.hits.iter().all(|hit| hit.is_output_line));
        }
    }

    #[test]
    fn block_search_scope_filters_surfaces_before_hits_are_collected() {
        let cache = [source(
            7,
            Some("needle command"),
            Some("needle output\nsecond needle"),
        )];
        let options = BlockSearchOptions::default();

        let command = search_blocks_with_options_filtered_in_scope(
            &cache,
            "needle",
            options,
            BlockSearchScope::Command,
            |_| true,
        )
        .unwrap();
        assert_eq!(command.hits.len(), 1);
        assert!(!command.hits[0].is_output_line);

        let output = search_blocks_with_options_filtered_in_scope(
            &cache,
            "needle",
            options,
            BlockSearchScope::Output,
            |_| true,
        )
        .unwrap();
        assert_eq!(output.hits.len(), 2);
        assert!(output.hits.iter().all(|hit| hit.is_output_line));

        assert_eq!(BlockSearchScope::All.cycled(), BlockSearchScope::Command);
        assert_eq!(BlockSearchScope::Command.cycled(), BlockSearchScope::Output);
        assert_eq!(BlockSearchScope::Output.cycled(), BlockSearchScope::All);
    }

    #[test]
    fn regex_match_spans_use_original_unicode_character_coordinates() {
        let cache = [source(9, None, Some("界界İY tail"))];
        let results = search_blocks_with_options(
            &cache,
            r"İ.",
            BlockSearchOptions {
                case_sensitive: true,
                regex: true,
                whole_word: false,
                one_per_block: false,
            },
        )
        .unwrap();
        assert_eq!(results.hits[0].match_span, Some(2..4));
    }

    #[test]
    fn invalid_or_oversized_regex_is_not_a_false_empty_result() {
        let cache = [source(1, Some("cargo test"), None)];
        assert!(matches!(
            search_blocks_with_options(
                &cache,
                "(",
                BlockSearchOptions {
                    case_sensitive: false,
                    regex: true,
                    whole_word: false,
                    one_per_block: false,
                },
            ),
            Err(BlockSearchQueryError::InvalidRegex(_))
        ));
        let hostile = match search_blocks_with_options(
            &cache,
            "(\u{1b}[31m\u{202e}",
            BlockSearchOptions {
                case_sensitive: false,
                regex: true,
                whole_word: false,
                one_per_block: false,
            },
        ) {
            Err(error) => error,
            Ok(_) => panic!("invalid regex"),
        };
        assert_eq!(hostile, BlockSearchQueryError::Unsafe);
        let shown = hostile.to_string();
        assert!(!shown.contains('\u{1b}'));
        assert!(!shown.contains('\u{202e}'));
        assert!(!shown.contains('\u{fffd}'));
        let oversized = "x".repeat(BLOCK_SEARCH_QUERY_MAX_BYTES + 1);
        assert!(matches!(
            search_blocks_with_options(
                &cache,
                &oversized,
                BlockSearchOptions {
                    case_sensitive: false,
                    regex: true,
                    whole_word: false,
                    one_per_block: false,
                },
            ),
            Err(BlockSearchQueryError::TooLong)
        ));
        assert!(search_blocks(&cache, &oversized).hits.is_empty());
        let oversized_whitespace = " ".repeat(BLOCK_SEARCH_QUERY_MAX_BYTES + 1);
        assert!(matches!(
            search_blocks_with_options(
                &cache,
                &oversized_whitespace,
                BlockSearchOptions::default(),
            ),
            Err(BlockSearchQueryError::TooLong)
        ));
        let bounded = bounded_block_search_query(format!(
            "{}🦀{}",
            "x".repeat(BLOCK_SEARCH_QUERY_MAX_BYTES),
            "tail".repeat(1024)
        ));
        assert!(bounded.len() > BLOCK_SEARCH_QUERY_MAX_BYTES);
        assert!(bounded.len() <= BLOCK_SEARCH_QUERY_MAX_BYTES + 4);
        assert_eq!(bounded.capacity(), bounded.len());
        assert!(bounded.is_char_boundary(bounded.len()));

        let mut huge_capacity = String::with_capacity(2 * 1024 * 1024);
        huge_capacity.push_str(&" ".repeat(BLOCK_SEARCH_QUERY_MAX_BYTES + 32));
        let compact = bounded_block_search_query(huge_capacity);
        assert!(compact.len() > BLOCK_SEARCH_QUERY_MAX_BYTES);
        assert_eq!(compact.capacity(), compact.len());
        assert!(validated_block_search_query(&compact).is_err());
        let spoofed = bounded_block_search_query("cargo\u{202e} test\u{1b}".into());
        assert_eq!(spoofed, "cargo\u{fffd} test");
        assert!(!spoofed.contains('\u{202e}'));
        assert!(!spoofed.contains('\u{1b}'));
        assert_eq!(
            validated_block_search_query(&spoofed),
            Err(BlockSearchQueryError::Unsafe)
        );
    }

    #[test]
    fn metadata_spaces_are_normalized_without_bypassing_the_query_budget() {
        assert_eq!(
            bounded_block_search_query("@目录树：“/my dir”　@编号:1　build".into()),
            "@目录树：“/my dir” @编号:1 build"
        );
        let prefix = "@exit:0　";
        let input = format!(
            "{prefix}{}",
            "x".repeat(BLOCK_SEARCH_QUERY_MAX_BYTES + 1 - prefix.len())
        );
        assert_eq!(
            validated_block_search_query(&bounded_block_search_query(input)),
            Err(BlockSearchQueryError::TooLong)
        );
    }

    #[test]
    fn marker_fractions_are_exact_row_ratios() {
        assert_eq!(marker_fractions(&[0, 25, 50], 100), vec![0.0, 0.25, 0.5]);
        // Rows at (or past) the total clamp to 1.0 instead of overshooting.
        assert_eq!(marker_fractions(&[150], 100), vec![1.0]);
        // A zero-row buffer yields no markers rather than dividing by zero.
        assert_eq!(marker_fractions(&[3], 0), Vec::<f32>::new());
        assert_eq!(marker_fractions(&[], 100), Vec::<f32>::new());
    }

    #[test]
    fn badge_only_fits_over_blank_trailing_cells() {
        let blank_tail: Vec<char> = "ls -la      ".chars().collect();
        assert!(badge_fits(blank_tail.iter().copied(), 5));
        assert!(!badge_fits(blank_tail.iter().copied(), 8)); // would cover the "a"
        assert!(!badge_fits(blank_tail.iter().copied(), 13)); // wider than the row
        let nul_tail: Vec<char> = vec!['x', '\0', '\0'];
        assert!(badge_fits(nul_tail.iter().copied(), 2));
    }

    #[test]
    fn block_search_window_follows_the_highlight_and_keeps_it_addressable() {
        const MAX: usize = 48;

        // Small result sets render whole — no windowing, no behavior change.
        assert_eq!(block_search_view_window(0, 0, MAX), 0..0);
        assert_eq!(block_search_view_window(10, 3, MAX), 0..10);
        assert_eq!(block_search_view_window(MAX, MAX - 1, MAX), 0..MAX);

        // Past the cap the page is exactly MAX rows and never runs off an end.
        let len = BLOCK_SEARCH_HIT_CAP;
        for selected in [0, 1, 23, 24, 200, len - 2, len - 1] {
            let window = block_search_view_window(len, selected, MAX);
            assert_eq!(window.len(), MAX, "selected={selected}");
            assert!(window.end <= len, "selected={selected}");
            assert!(
                window.contains(&selected),
                "selected={selected} fell outside {window:?}"
            );
        }
        assert_eq!(block_search_view_window(len, 0, MAX).start, 0);
        assert_eq!(block_search_view_window(len, len - 1, MAX).end, len);

        // The page only shifts when the highlight leaves it, so stepping one
        // row at a time does not re-page (and re-lay-out) on every keypress.
        let a = block_search_view_window(len, 100, MAX);
        let b = block_search_view_window(len, 101, MAX);
        assert_eq!(b.start, a.start + 1);
        assert_eq!(
            block_search_view_window(len, 5, MAX),
            block_search_view_window(len, 6, MAX)
        );

        // The scroll fraction is relative to the WINDOW, since the list widget
        // holds only those rows; against the full count it would scroll to the
        // wrong row and lose the highlight entirely.
        let window = block_search_view_window(len, 300, MAX);
        let offset = block_search_window_offset(&window, 300);
        assert!((0.0..=1.0).contains(&offset), "{offset}");
        assert_eq!(block_search_window_offset(&(0..1), 0), 0.0);
        assert_eq!(block_search_window_offset(&(0..0), 0), 0.0);
        assert_eq!(block_search_window_offset(&(10..20), 10), 0.0);
        assert_eq!(block_search_window_offset(&(10..20), 19), 1.0);
        // A selection outside the window clamps instead of producing a
        // fraction outside the track.
        assert_eq!(block_search_window_offset(&(10..20), 0), 0.0);
        assert_eq!(block_search_window_offset(&(10..20), 999), 1.0);

        // A stale selection past the end still yields an in-range page.
        let clamped = block_search_view_window(len, len + 99, MAX);
        assert_eq!(clamped.end, len);
        assert_eq!(clamped.len(), MAX);
    }

    #[test]
    fn selection_navigation_passthrough_has_two_distinct_causes() {
        // Passthrough is NOT a synonym for "this pane has no blocks". It also
        // means "step toward the newer end with nothing selected", which is
        // deliberately unowned because Up is the entry point. Callers that
        // explain a refusal must tell the two apart, or they blame missing
        // shell integration on a pane full of working blocks.
        assert_eq!(
            selection_navigation(&[], None, false),
            SelectionNavigation::Passthrough
        );
        assert_eq!(
            selection_navigation(&[], None, true),
            SelectionNavigation::Passthrough
        );

        let ids = [10, 20, 30];
        assert_eq!(
            selection_navigation(&ids, None, false),
            SelectionNavigation::Passthrough,
            "newer-with-no-selection passes through on a populated pane"
        );
        // Up on the same populated pane enters at the newest block, which is
        // why the refusal message can point the user at it.
        assert_eq!(
            selection_navigation(&ids, None, true),
            SelectionNavigation::Select(30)
        );
        // A selection that no longer matches any live id behaves like none.
        assert_eq!(
            selection_navigation(&ids, Some(999), false),
            SelectionNavigation::Passthrough
        );
    }

    #[test]
    fn collapse_toggle_refuses_without_a_selection_or_retained_output() {
        use CollapseToggle::{Collapse, Expand, NoRetainedOutput, NoSelection};

        // A chord has no pointer, so with nothing selected there is no target
        // — never the newest block, which the copy verbs fall back to.
        assert_eq!(collapse_toggle(None, false, true), NoSelection);
        assert_eq!(collapse_toggle(None, true, true), NoSelection);

        assert_eq!(collapse_toggle(Some(7), false, true), Collapse);
        assert_eq!(collapse_toggle(Some(7), true, true), Expand);
        // Folding a block whose output rows are gone would put a summary row
        // in front of content that no longer exists.
        assert_eq!(collapse_toggle(Some(7), false, false), NoRetainedOutput);
        // Unfolding stays available even then, so a fold is always undoable.
        assert_eq!(collapse_toggle(Some(7), true, false), Expand);
    }

    #[test]
    fn badge_ladder_shortens_without_ever_changing_the_reported_outcome() {
        let rungs = |outcome, duration, seen, provenance, clock: Option<&str>| -> Vec<String> {
            badge_ladder(
                outcome,
                duration,
                seen,
                provenance,
                clock.map(str::to_string),
            )
            .collect()
        };

        // A boundary-inferred kill is the longest badge there is, and the one
        // that used to disappear entirely on a long command line.
        let inferred = rungs(
            BlockOutcome::Failed(137),
            Some(92_000),
            true,
            CompletionProvenance::BoundaryInferred,
            Some("14:03"),
        );
        assert!(inferred.len() >= 5, "{inferred:?}");
        assert_eq!(
            inferred.first().map(String::as_str),
            Some("✗ exit:137 SIGKILL · 1m32s · inferred · 14:03")
        );
        assert_eq!(inferred.last().map(String::as_str), Some("✗~"));
        // Monotonically shorter, so the fit test can stop at the first hit.
        for pair in inferred.windows(2) {
            assert!(
                pair[1].chars().count() < pair[0].chars().count(),
                "{pair:?} is not shorter"
            );
        }
        // Every rung keeps the failure glyph, and none can be mistaken for a
        // clean completion: the lifecycle mark outlives the spelled-out word.
        for rung in &inferred {
            assert!(rung.starts_with('✗'), "{rung}");
            assert!(!rung.contains('✓'), "{rung}");
            assert!(
                rung.contains("inferred") || rung.ends_with(LIFECYCLE_SHORT_MARK),
                "{rung} dropped every lifecycle warning"
            );
        }
        // The exit code survives well past the point the old single-length
        // badge would have been dropped.
        assert!(inferred[inferred.len() - 2].contains("exit:137"));

        // A healthy success carries no mark, and collapsed duplicate rungs are
        // not emitted twice.
        let healthy = rungs(
            BlockOutcome::Success,
            Some(1_500),
            true,
            CompletionProvenance::ShellReported,
            None,
        );
        assert_eq!(healthy, vec!["✓ 1.5s".to_string(), "✓".to_string()]);

        // Background output has no command lifecycle, so it never gains a mark.
        let background = rungs(
            BlockOutcome::Background,
            None,
            false,
            CompletionProvenance::Unknown,
            None,
        );
        assert_eq!(
            background,
            vec!["↻ Background".to_string(), "↻".to_string()]
        );
        for rung in &background {
            assert!(!rung.ends_with(LIFECYCLE_SHORT_MARK), "{rung}");
        }

        // No clock suffix unless the block is selected and has a finish time.
        let unselected = rungs(
            BlockOutcome::Failed(1),
            Some(500),
            true,
            CompletionProvenance::ShellReported,
            None,
        );
        assert_eq!(
            unselected.first().map(String::as_str),
            Some("✗ exit:1 · 500ms")
        );
    }

    #[test]
    fn borrowed_badge_tail_matches_materialized_rows_and_only_visits_tail() {
        let alphabet = [' ', '\0', 'x', '界', '\u{fffd}'];
        let mut seed = 7u64;
        for len in 0..128 {
            let row: Vec<char> = (0..len)
                .map(|_| {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    alphabet[(seed >> 32) as usize % alphabet.len()]
                })
                .collect();
            for needed in 0..=len + 2 {
                let expected = needed <= row.len()
                    && row[row.len() - needed..]
                        .iter()
                        .all(|&ch| ch == ' ' || ch == '\0');
                assert_eq!(badge_fits(row.iter().copied(), needed), expected);
            }
        }
        let row = [' '; 1000];
        let visits = std::cell::Cell::new(0);
        assert!(badge_fits(
            row.iter().map(|&ch| {
                visits.set(visits.get() + 1);
                ch
            }),
            12
        ));
        assert_eq!(visits.get(), 12, "only the badge tail needs inspection");
        visits.set(0);
        assert!(!badge_fits(
            row.iter().map(|&ch| {
                visits.set(visits.get() + 1);
                ch
            }),
            1001
        ));
        assert_eq!(visits.get(), 0, "oversized badges need no cell reads");
    }

    #[test]
    fn borrowed_badge_anchor_preserves_view_identity_and_eligible_row_budget() {
        let mut visited = Vec::new();
        assert_eq!(
            first_fitting_badge_row([4, 9, 20, 30], |row| {
                visited.push(row);
                row == 20
            }),
            Some(20)
        );
        assert_eq!(visited, [4, 9, 20]);
        visited.clear();
        assert_eq!(
            first_fitting_badge_row([4, 9, 20, 30], |row| {
                visited.push(row);
                row == 30
            }),
            None
        );
        assert_eq!(visited, [4, 9, 20], "never inspect the fourth eligible row");
    }

    #[test]
    fn running_badge_anchors_to_the_first_fitting_row_within_a_short_window() {
        let full: Vec<char> = "xxxxxxxxxxxx".chars().collect();
        let free: Vec<char> = "ls -la      ".chars().collect();
        fn fit(rows: &[&Vec<char>], needed: usize) -> Option<usize> {
            first_fitting_badge_row(0..rows.len(), |index| {
                badge_fits(rows[index].iter().copied(), needed)
            })
        }

        // The card's own top row wins whenever it can hold the badge.
        assert_eq!(fit(&[&free, &free], 5), Some(0));
        // A full top row (long command, or an output line under it) hands the
        // badge to the next visible card row instead of dropping it, which is
        // what used to happen once the header scrolled off.
        assert_eq!(fit(&[&full, &free], 5), Some(1));
        // The search is bounded, so the chip cannot wander down the screen.
        let mut deep: Vec<&Vec<char>> = vec![&full; BADGE_ANCHOR_WINDOW];
        deep.push(&free);
        assert_eq!(fit(&deep, 5), None);
        // No visible card rows, or none wide enough, paints nothing.
        assert_eq!(fit(&[], 5), None);
        assert_eq!(fit(&[&free, &free], 13), None);
    }

    #[test]
    fn background_block_is_never_a_failed_action_target() {
        // A commandless zone with a raw nonzero status stays Background, so
        // the menu never offers Fix/Explain/Retry for it; a real command with
        // no reported status stays Unknown rather than failed.
        assert_eq!(classify(None, Some(1)), BlockOutcome::Background);
        assert_eq!(classify(Some("  "), Some(1)), BlockOutcome::Background);
        assert_eq!(classify(Some("false"), None), BlockOutcome::Unknown);
        assert!(matches!(
            classify(Some("false"), Some(1)),
            BlockOutcome::Failed(1)
        ));
    }

    #[test]
    fn agent_eligibility_rejects_truncated_blank_oversized_and_cwdless() {
        let ok = failed_block_agent_disabled_reason(Some("cargo test"), false, Some("/work"));
        assert_eq!(ok, None);
        assert_eq!(
            failed_block_agent_disabled_reason(Some("cargo test"), true, Some("/work")),
            Some("the command capture is truncated or unavailable")
        );
        // A missing command whose producer set the truncated flag reports the
        // truncation rather than being reclassified as background.
        assert_eq!(
            failed_block_agent_disabled_reason(None, true, Some("/work")),
            Some("the command capture is truncated or unavailable")
        );
        assert_eq!(
            failed_block_agent_disabled_reason(None, false, Some("/work")),
            Some("the block has no command")
        );
        assert_eq!(
            failed_block_agent_disabled_reason(Some(" \t"), false, Some("/work")),
            Some("the block has no command")
        );
        let oversized = "x".repeat(FAILED_BLOCK_COMMAND_MAX_BYTES + 1);
        assert_eq!(
            failed_block_agent_disabled_reason(Some(&oversized), false, Some("/work")),
            Some("the command exceeds the Agent context limit")
        );
        let at_limit = "x".repeat(FAILED_BLOCK_COMMAND_MAX_BYTES);
        assert_eq!(
            failed_block_agent_disabled_reason(Some(&at_limit), false, Some("/work")),
            None
        );
        assert_eq!(
            failed_block_agent_disabled_reason(Some("cargo test"), false, None),
            Some("the command working directory is unavailable")
        );
        assert_eq!(
            failed_block_agent_disabled_reason(Some("cargo test"), false, Some("  ")),
            Some("the command working directory is unavailable")
        );
        assert_eq!(
            failed_block_agent_disabled_reason(Some("cargo \u{202e}test"), false, Some("/work")),
            Some("the command contains control or visual-spoofing characters")
        );
        assert_eq!(
            failed_block_agent_disabled_reason(Some("cargo test\u{fffd}"), false, Some("/work")),
            Some("the command contains control or visual-spoofing characters")
        );
        assert_eq!(
            failed_block_agent_disabled_reason(Some("cargo test"), false, Some("/work\u{202e}")),
            Some("the command working directory contains control or visual-spoofing characters")
        );
        assert_eq!(
            failed_block_agent_disabled_reason(Some("cargo test"), false, Some("/work\u{fffd}")),
            Some("the command working directory contains control or visual-spoofing characters")
        );
    }

    #[test]
    fn verified_cwd_requires_independent_agreement() {
        assert!(verified_local_command_cwd(
            "/work/app",
            Some("/work/app"),
            Some("/work/app")
        ));
        // No reported cwd still verifies against the process observation.
        assert!(verified_local_command_cwd(
            "/work/app",
            None,
            Some("/work/app")
        ));
        assert!(!verified_local_command_cwd(
            "relative/dir",
            Some("relative/dir"),
            Some("relative/dir")
        ));
        assert!(!verified_local_command_cwd("/work/app", None, None));
        assert!(!verified_local_command_cwd(
            "/work/app",
            Some("/elsewhere"),
            Some("/work/app")
        ));
        // SSH/tmux-style wrapper: the local process cwd is not the reported
        // workspace, so execution authority fails closed.
        assert!(!verified_local_command_cwd(
            "/remote/work",
            Some("/remote/work"),
            Some("/home/user")
        ));
    }

    #[test]
    fn retry_replay_composes_agent_rules_with_single_line_and_cwd_match() {
        let eligible = retry_replay_disabled_reason(
            Some("cargo test"),
            false,
            Some("/work/app"),
            Some("/work/app"),
            Some("/work/app"),
        );
        assert_eq!(eligible, None);
        // Replay preserves the exact reviewed command, so even a trailing
        // newline fails the shared control-character gate.
        assert_eq!(
            retry_replay_disabled_reason(
                Some("cargo test\n"),
                false,
                Some("/work/app"),
                Some("/work/app"),
                Some("/work/app"),
            ),
            Some("the command contains control or visual-spoofing characters")
        );
        assert_eq!(
            retry_replay_disabled_reason(
                Some("cargo test\n cargo clippy"),
                false,
                Some("/work/app"),
                Some("/work/app"),
                Some("/work/app"),
            ),
            Some("the command contains control or visual-spoofing characters")
        );
        assert_eq!(
            retry_replay_disabled_reason(
                Some("cargo test"),
                true,
                Some("/work/app"),
                Some("/work/app"),
                Some("/work/app"),
            ),
            Some("the command capture is truncated or unavailable")
        );
        assert_eq!(
            retry_replay_disabled_reason(
                Some("cargo test"),
                false,
                Some("/work/app"),
                Some("/work/app"),
                Some("/home/user"),
            ),
            Some("the recorded cwd does not match the shell's current directory")
        );
        assert_eq!(
            retry_replay_disabled_reason(Some("cargo test"), false, Some("/work/app"), None, None,),
            Some("the recorded cwd does not match the shell's current directory")
        );
        assert_eq!(
            retry_replay_disabled_reason(None, false, None, None, None),
            Some("the block has no command")
        );
    }
}
