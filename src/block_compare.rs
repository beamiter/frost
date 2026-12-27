//! Read-only command comparison and exact selection export from native Review.

use super::{
    block_export, block_review,
    comparison_context::{self, Change},
    BlockReview, Frost, Message, ToastKind,
};
use block_export::{SessionExportFormat, SessionExportSnapshot};
use iced::Task;
use jterm_core::output_compare::{compare, OutputSnapshot};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

static COMPARISON_BUSY: AtomicBool = AtomicBool::new(false);
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ComparisonSource {
    Selected,
    Previous,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChangeSide {
    Before,
    After,
}

/// Classify one contiguous edit group, independently of whether its raw
/// lines can be copied. A replacement may add and remove different counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ChangeFilter {
    #[default]
    All,
    Added,
    Removed,
    Replaced,
}

impl ChangeFilter {
    pub const OPTIONS: [Self; 4] = [Self::All, Self::Added, Self::Removed, Self::Replaced];

    fn kind(change: &Change) -> Self {
        if change.deletions == 0 {
            Self::Added
        } else if change.additions == 0 {
            Self::Removed
        } else {
            Self::Replaced
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Added => "Added",
            Self::Removed => "Removed",
            Self::Replaced => "Replaced",
        }
    }
}

/// A queued copy belongs to the exact selection that created it. Switching
/// filters, even away and back to the same ordinal, retires the old target.
#[derive(Clone, Debug)]
pub(crate) struct ChangeTarget {
    request_id: u64,
    index: usize,
    generation: Arc<()>,
}

impl PartialEq for ChangeTarget {
    fn eq(&self, other: &Self) -> bool {
        self.request_id == other.request_id
            && self.index == other.index
            && Arc::ptr_eq(&self.generation, &other.generation)
    }
}

/// Source line numbers refer to the retained snapshot, not the escaped
/// report. Keep the LF (or CRLF) on each terminated line and never infer a
/// final newline from the diff's own line endings.
struct SourceLines<'a> {
    text: &'a str,
    offsets: Vec<usize>,
}

impl<'a> SourceLines<'a> {
    fn new(text: &'a str) -> Self {
        let mut offset = 0;
        let mut offsets = vec![0];
        for line in text.split_inclusive('\n') {
            offset += line.len();
            offsets.push(offset);
        }
        Self { text, offsets }
    }

    fn extract(&self, first: usize, count: usize) -> Option<Box<str>> {
        if count == 0 {
            return None;
        }
        let start = first.checked_sub(1)?;
        let end = start.checked_add(count)?;
        let text = self
            .text
            .get(*self.offsets.get(start)?..*self.offsets.get(end)?)?;
        // A CR is structural only as part of CRLF. Reject a whole side
        // rather than silently removing controls or keeping escaped glyphs.
        if text
            .split("\r\n")
            .any(crate::review_text::message_is_unsafe)
        {
            return None;
        }
        Some(text.into())
    }
}

/// Built on the comparison worker only for complete reports. Each source
/// byte occurs in at most one change, bounded by the engine's input limits.
#[derive(Debug)]
struct OriginalChange {
    before: Option<Box<str>>,
    after: Option<Box<str>>,
}

#[derive(Clone, Debug)]
pub(crate) struct ComparisonState {
    pub request_id: u64,
    pub source: ComparisonSource,
    phase: ComparisonPhase,
}

#[derive(Clone, Debug)]
enum ComparisonPhase {
    Pending,
    Failed,
    Ready(Changes),
}

/// All coordinates point into a particular rendered string. Only the ordinal
/// survives a switch between the full and compact views.
#[derive(Clone, Debug, Default)]
struct Changes {
    full: Arc<[Change]>,
    originals: Arc<[OriginalChange]>,
    compact: Option<(Arc<str>, Arc<[Change]>)>,
    focused: bool,
    // Build the sorted ordinals once on the worker. Both rendered views
    // and all clipboard payloads keep their original full-report indices.
    groups: [Arc<[usize]>; 4],
    filter: ChangeFilter,
    position: Option<usize>,
    generation: Arc<()>,
    limit_note: Option<Arc<str>>,
}

impl Changes {
    fn index(&self) -> &[Change] {
        if let Some((_, changes)) = &self.compact {
            if self.focused {
                return changes;
            }
        }
        &self.full
    }

    fn ordinals(&self) -> &[usize] {
        &self.groups[self.filter as usize]
    }

    fn selected(&self) -> Option<usize> {
        self.ordinals().get(self.position?).copied()
    }

    fn select(&mut self, position: usize) {
        self.position = Some(position);
        self.generation = Arc::new(());
    }
}

impl ComparisonState {
    pub fn ready(&self) -> bool {
        matches!(self.phase, ComparisonPhase::Ready(_))
    }

    fn ready_mut(&mut self, request_id: u64) -> Option<&mut Changes> {
        match &mut self.phase {
            ComparisonPhase::Ready(changes) if self.request_id == request_id => Some(changes),
            _ => None,
        }
    }

    pub fn context_toggle(&self) -> Option<&'static str> {
        match &self.phase {
            ComparisonPhase::Ready(changes) if changes.compact.is_some() => {
                Some(if changes.focused {
                    "Show all lines"
                } else {
                    "Focus changes"
                })
            }
            _ => None,
        }
    }

    pub fn focused_text(&self) -> Option<&str> {
        match &self.phase {
            ComparisonPhase::Ready(changes) if changes.focused => {
                changes.compact.as_ref().map(|(text, _)| text.as_ref())
            }
            _ => None,
        }
    }

    pub fn toggle_context(&mut self, request_id: u64) -> bool {
        if let Some(changes) = self.ready_mut(request_id).filter(|c| c.compact.is_some()) {
            changes.focused = !changes.focused;
            return true;
        }
        false
    }

    pub fn changes(&self) -> &[Change] {
        match &self.phase {
            ComparisonPhase::Ready(changes) => changes.index(),
            _ => &[],
        }
    }

    pub fn selected(&self) -> Option<usize> {
        match &self.phase {
            ComparisonPhase::Ready(changes) => changes.selected(),
            _ => None,
        }
    }

    pub fn target(&self) -> Option<ChangeTarget> {
        let ComparisonPhase::Ready(changes) = &self.phase else {
            return None;
        };
        Some(ChangeTarget {
            request_id: self.request_id,
            index: changes.selected()?,
            generation: changes.generation.clone(),
        })
    }

    pub fn filter(&self) -> ChangeFilter {
        match &self.phase {
            ComparisonPhase::Ready(changes) => changes.filter,
            _ => ChangeFilter::All,
        }
    }

    pub fn count(&self, filter: ChangeFilter) -> usize {
        match &self.phase {
            ComparisonPhase::Ready(changes) => changes.groups[filter as usize].len(),
            _ => 0,
        }
    }

    pub fn limited(&self) -> bool {
        matches!(&self.phase, ComparisonPhase::Ready(changes) if changes.limit_note.is_some())
    }

    pub fn set_filter(&mut self, request_id: u64, filter: ChangeFilter) -> bool {
        let Some(changes) = self.ready_mut(request_id) else {
            return false;
        };
        let ordinals = &changes.groups[filter as usize];
        if filter == changes.filter || ordinals.is_empty() {
            return false;
        }
        let position = changes
            .selected()
            .and_then(|index| ordinals.binary_search(&index).ok())
            .unwrap_or(0);
        changes.filter = filter;
        changes.select(position);
        true
    }

    fn next_filter(&self, reverse: bool) -> Option<ChangeFilter> {
        let options = ChangeFilter::OPTIONS;
        let current = self.filter() as usize;
        (1..options.len())
            .map(|offset| {
                let delta = if reverse {
                    options.len() - offset
                } else {
                    offset
                };
                options[(current + delta) % options.len()]
            })
            .find(|&filter| self.count(filter) > 0)
    }

    fn side_text(&self, side: ChangeSide) -> Option<&str> {
        let ComparisonPhase::Ready(changes) = &self.phase else {
            return None;
        };
        let original = changes.originals.get(changes.selected()?)?;
        match side {
            ChangeSide::Before => original.before.as_deref(),
            ChangeSide::After => original.after.as_deref(),
        }
    }

    pub(crate) fn can_copy_side(&self, side: ChangeSide) -> bool {
        self.side_text(side).is_some()
    }

    pub fn step(&mut self, request_id: u64, previous: bool) -> bool {
        let Some(changes) = self.ready_mut(request_id) else {
            return false;
        };
        let count = changes.ordinals().len();
        if count == 0 {
            return false;
        }
        changes.select(match (changes.position, previous) {
            (None | Some(0), true) => count - 1,
            (Some(i), true) => i - 1,
            (None, false) => 0,
            (Some(i), false) => (i + 1) % count,
        });
        true
    }

    pub fn shortcut(
        &self,
        key: &iced::keyboard::Key,
        modifiers: iced::keyboard::Modifiers,
        repeat: bool,
    ) -> Option<Message> {
        use iced::keyboard::{key::Named, Key, Modifiers};
        if repeat || !self.ready() {
            return None;
        }
        let id = self.request_id;
        match key {
            Key::Named(Named::F7)
                if modifiers == Modifiers::CTRL
                    || modifiers == (Modifiers::CTRL | Modifiers::SHIFT) =>
            {
                Some(Message::BlockComparisonFilter(
                    id,
                    self.next_filter(modifiers.shift())?,
                ))
            }
            Key::Named(Named::F7)
                if self.count(self.filter()) > 0
                    && (modifiers.is_empty() || modifiers == Modifiers::SHIFT) =>
            {
                Some(Message::BlockComparisonStep(id, modifiers.shift()))
            }
            Key::Character(c)
                if modifiers == Modifiers::CTRL
                    && c.eq_ignore_ascii_case("g")
                    && self.context_toggle().is_some() =>
            {
                Some(Message::BlockComparisonToggle(id))
            }
            Key::Character(c) if modifiers == Modifiers::CTRL && c.eq_ignore_ascii_case("c") => {
                Some(Message::BlockComparisonCopyChange(self.target()?, None))
            }
            Key::Character(c) if modifiers == Modifiers::ALT => {
                let side = match c.as_str() {
                    "1" => ChangeSide::Before,
                    "2" => ChangeSide::After,
                    _ => return None,
                };
                self.can_copy_side(side)
                    .then_some(Message::BlockComparisonCopyChange(
                        self.target()?,
                        Some(side),
                    ))
            }
            _ => None,
        }
    }

    pub fn position_label(&self) -> String {
        let ComparisonPhase::Ready(changes) = &self.phase else {
            return String::new();
        };
        let Some(position) = changes.position else {
            return "Select a change with F7".into();
        };
        let ordinals = changes.ordinals();
        let change = &changes.full[ordinals[position]];
        let kind = ChangeFilter::kind(change).label();
        let mut label = format!("{} / {}  ·  {kind}", position + 1, ordinals.len());
        if change.deletions > 0 {
            label.push_str(&format!(
                "  ·  Before L{} −{}",
                change.before, change.deletions
            ));
        }
        if change.additions > 0 {
            label.push_str(&format!(
                "  ·  After L{} +{}",
                change.after, change.additions
            ));
        }
        label
    }
}

#[derive(Clone, Debug)]
struct ComparisonReport {
    full: String,
    changes: Changes,
}

/// The engine sees only the escaped diff. Shift its validated ranges once
/// on the worker, past the metadata and summary shown in both views.
fn report_offsets(mut changes: Vec<Change>, prefix: usize) -> Arc<[Change]> {
    for change in &mut changes {
        for range in [&mut change.removed, &mut change.added] {
            range.start += prefix;
            range.end += prefix;
        }
    }
    changes.into()
}

#[derive(Clone, Debug)]
pub(crate) struct ComparisonResult {
    session_id: usize,
    ids: Vec<u64>,
    request_id: u64,
    body: Result<ComparisonReport, String>,
}

struct ComparisonPermit;

impl ComparisonPermit {
    fn acquire() -> Option<Self> {
        COMPARISON_BUSY
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for ComparisonPermit {
    fn drop(&mut self) {
        COMPARISON_BUSY.store(false, Ordering::Release);
    }
}

fn comparison_report(snapshot: &SessionExportSnapshot) -> Result<ComparisonReport, String> {
    if snapshot.blocks.len() != 2 || snapshot.blocks[0].id == snapshot.blocks[1].id {
        return Err("Select exactly two different retained blocks to compare.".into());
    }
    if snapshot.blocks.iter().any(|block| {
        !block.command_truncated
            && block
                .command
                .as_deref()
                .is_none_or(|command| command.trim().is_empty())
    }) {
        return Err("Choose two command blocks; background output is not a command result.".into());
    }
    if let Some(block) = snapshot
        .blocks
        .iter()
        .find(|block| block.output_unavailable)
    {
        return Err(format!(
            "Block #{} no longer has retained output. No comparison was made; unavailable output is not empty output.",
            block.id
        ));
    }
    let before = &snapshot.blocks[0];
    let after = &snapshot.blocks[1];
    let comparison = compare(
        OutputSnapshot {
            text: &before.output,
            truncated: before.output_truncated,
        },
        OutputSnapshot {
            text: &after.output,
            truncated: after.output_truncated,
        },
    );
    let mut body = format!(
        "Pane session {} · earlier → later\n\n",
        snapshot.pane_session_id
    );
    for (label, block) in [("Before", before), ("After", after)] {
        body.push_str(&format!(
            "{label} · block #{}\nCommand: {}{}\nDirectory: {}\nExit: {} · duration: {}\nFinished (Unix ms): {}\nCompletion: {}\n\n",
            block.id,
            block_review::preview(block.command.as_deref().unwrap_or("Command unavailable"), 4096),
            if block.command_truncated { " [command truncated]" } else { "" },
            block_review::preview(block.cwd.as_deref().unwrap_or("Not reported"), 2048),
            block.exit_code.map(|code| code.to_string()).unwrap_or_else(|| "Not reported".into()),
            block.duration_ms.map(|ms| format!("{ms} ms")).unwrap_or_else(|| "Not reported".into()),
            block.finished_at_ms.map(|ms| ms.to_string()).unwrap_or_else(|| "Not reported".into()),
            super::block_mode::lifecycle_detail(block.start_mark_seen, block.completion_provenance),
        ));
    }
    let summary = comparison.summary();
    body.push_str(&summary);
    body.push_str("\n\n");
    let mut changes = Changes::default();
    if let Some(layout) = comparison_context::analyze(&comparison.text) {
        changes.full = report_offsets(layout.full, body.len());
        let mut groups: [Vec<usize>; 4] = Default::default();
        for (index, change) in changes.full.iter().enumerate() {
            groups[ChangeFilter::All as usize].push(index);
            groups[ChangeFilter::kind(change) as usize].push(index);
        }
        changes.groups = groups.map(Arc::from);
        changes.compact = layout.compact.map(|(diff, index)| {
            (
                Arc::from(format!("{body}{diff}")),
                report_offsets(index, body.len()),
            )
        });
        changes.focused = changes.compact.is_some();
        if comparison.is_complete() {
            let before = SourceLines::new(&before.output);
            let after = SourceLines::new(&after.output);
            changes.originals = changes
                .full
                .iter()
                .map(|edit| OriginalChange {
                    before: before.extract(edit.before, edit.deletions),
                    after: after.extract(edit.after, edit.additions),
                })
                .collect();
        } else {
            changes.limit_note = Some(summary.into());
        }
    }
    body.push_str(&comparison.text);
    Ok(ComparisonReport {
        full: body,
        changes,
    })
}

impl Frost {
    /// A Review footer acts on its original exact set. It cannot quietly turn
    /// a clipped 128-record preview into a successful partial-selection export.
    pub(crate) fn block_review_sources_current(&self, review: &BlockReview) -> bool {
        self.sessions.get(self.active).is_some_and(|session| {
            if session.id != review.session_id
                || !self.config.supports_command_navigation()
                || session.terminal.is_alt_buffer_active()
                || review
                    .comparison
                    .as_ref()
                    .is_some_and(|state| state.source == ComparisonSource::Previous)
                || review.ids.is_empty()
                || review.ids.len() > block_export::MAX_SELECTED_BLOCKS
                || session.block_selection.len() != review.ids.len()
            {
                return false;
            }
            let ids: Vec<_> = session
                .terminal
                .command_zones
                .iter()
                .filter(|zone| session.block_selection.contains(zone.id))
                .map(|zone| zone.id)
                .collect();
            ids == review.ids
        })
    }

    fn review_source_ids(&self, from_review: bool) -> Result<Vec<u64>, String> {
        let session = self.sessions.get(self.active).ok_or("No active pane.")?;
        if from_review {
            let review = self
                .block_review
                .as_ref()
                .ok_or("Reopen the selection review.")?;
            if !self.block_review_sources_current(review) {
                return Err("Selection changed or a source was evicted. Review the complete selection again.".into());
            }
            Ok(review.ids.clone())
        } else {
            let ids: Vec<_> = session
                .terminal
                .command_zones
                .iter()
                .filter(|zone| session.block_selection.contains(zone.id))
                .map(|zone| zone.id)
                .collect();
            if ids.len() != session.block_selection.len() {
                return Err(
                    "A selected block was evicted. Select the retained blocks again.".into(),
                );
            }
            Ok(ids)
        }
    }

    fn selection_export_snapshot(
        &self,
        from_review: bool,
    ) -> Result<SessionExportSnapshot, String> {
        let ids = self.review_source_ids(from_review)?;
        let session = self.sessions.get(self.active).ok_or("No active pane.")?;
        block_export::snapshot_selected(&session.terminal, session.id, &ids)
            .map_err(|error| error.to_string())
    }

    fn comparison_snapshot(
        &self,
        source: ComparisonSource,
        from_review: bool,
    ) -> Result<SessionExportSnapshot, String> {
        let session = self.sessions.get(self.active).ok_or("No active pane.")?;
        let ids = self.review_source_ids(from_review)?;
        let pair = match source {
            ComparisonSource::Selected => <[u64; 2]>::try_from(ids)
                .map_err(|_| "Select exactly two completed blocks to compare their output.")?,
            ComparisonSource::Previous => {
                crate::previous_run::previous_pair(&session.terminal, &ids)?
            }
        };
        block_export::snapshot_selected(&session.terminal, session.id, &pair)
            .map_err(|error| error.to_string())
    }

    pub(crate) fn block_export_selected_task(
        &mut self,
        format: SessionExportFormat,
        from_review: bool,
    ) -> Task<Message> {
        if !self.ensure_block_action_available("Selected block export") {
            return Task::none();
        }
        if self.block_export_in_flight {
            self.push_toast("A block export is already in progress", ToastKind::Info);
            return Task::none();
        }
        match self.selection_export_snapshot(from_review) {
            Ok(snapshot) => self.start_block_export(snapshot, format, "selected blocks"),
            Err(error) => {
                self.push_toast(
                    format!("Could not export selection: {error}"),
                    ToastKind::Warning,
                );
                Task::none()
            }
        }
    }

    pub(crate) fn block_compare_task(
        &mut self,
        source: ComparisonSource,
        from_review: bool,
    ) -> Task<Message> {
        if !self.ensure_block_action_available("Compare output") {
            return Task::none();
        }
        let Some(permit) = ComparisonPermit::acquire() else {
            self.push_toast(
                "An output comparison is already in progress.",
                ToastKind::Info,
            );
            return Task::none();
        };
        let snapshot = match self.comparison_snapshot(source, from_review) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.push_toast(
                    format!("Could not compare output: {error}"),
                    ToastKind::Warning,
                );
                return Task::none();
            }
        };
        let session_id = snapshot.pane_session_id;
        let ids: Vec<_> = snapshot.blocks.iter().map(|block| block.id).collect();
        let request_id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
        self.block_review = Some(BlockReview::comparing(session_id, &ids, request_id, source));
        let compare = Task::perform(
            async move {
                let body = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    comparison_report(&snapshot)
                })
                .await
                .unwrap_or_else(|error| Err(format!("Comparison worker failed: {error}")));
                ComparisonResult {
                    session_id,
                    ids,
                    request_id,
                    body,
                }
            },
            Message::BlockComparisonFinished,
        );
        Task::batch([
            compare,
            iced::widget::operation::snap_to(
                crate::BLOCK_REVIEW_SCROLL_ID,
                iced::widget::operation::RelativeOffset::START,
            ),
        ])
    }

    pub(crate) fn finish_block_comparison(&mut self, result: ComparisonResult) {
        if let Some(review) = &mut self.block_review {
            review.accept_comparison(result);
        }
    }

    pub(crate) fn copy_block_comparison(&self, request_id: u64) -> Task<Message> {
        self.block_review
            .as_ref()
            .and_then(|review| review.comparison_copy(request_id))
            .map_or_else(Task::none, iced::clipboard::write)
    }
}

impl BlockReview {
    fn comparing(
        session_id: usize,
        ids: &[u64],
        request_id: u64,
        source: ComparisonSource,
    ) -> Self {
        let title = match source {
            ComparisonSource::Selected => "Compare output",
            ComparisonSource::Previous => "Compare with previous run",
        };
        Self {
            action_scope: Arc::new(()),
            session_id,
            ids: ids.to_vec(),
            title: format!("{title} · #{} → #{}", ids[0], ids[1]),
            body: "Comparing the two retained output snapshots…".into(),
            annotations: None,
            commands: None,
            command_error: None,
            bracketed: false,
            comparison: Some(ComparisonState {
                request_id,
                source,
                phase: ComparisonPhase::Pending,
            }),
        }
    }

    fn accept_comparison(&mut self, result: ComparisonResult) {
        let Some(state) = self.comparison.as_mut() else {
            return;
        };
        if state.request_id != result.request_id
            || self.session_id != result.session_id
            || self.ids != result.ids
            || !matches!(state.phase, ComparisonPhase::Pending)
        {
            return;
        }
        self.action_scope = Arc::new(());
        match result.body {
            Ok(report) => {
                self.body = report.full;
                state.phase = ComparisonPhase::Ready(report.changes);
            }
            Err(error) => {
                self.body = error;
                state.phase = ComparisonPhase::Failed;
            }
        }
    }

    pub(crate) fn copy_current_change(
        &self,
        target: &ChangeTarget,
        side: Option<ChangeSide>,
    ) -> Option<String> {
        if self.comparison.as_ref()?.target().as_ref() != Some(target) {
            return None;
        }
        match side {
            Some(side) => self.copy_change_side(target.request_id, target.index, side),
            None => self.copy_change_text(target.request_id, target.index),
        }
    }

    fn copy_change_text(&self, request_id: u64, selected: usize) -> Option<String> {
        let state = self.comparison.as_ref()?;
        let ComparisonPhase::Ready(changes) = &state.phase else {
            return None;
        };
        if state.request_id != request_id || changes.selected() != Some(selected) {
            return None;
        }
        let change = changes.full.get(selected)?;
        let text = self.body.get(change.removed.start..change.added.end)?;
        Some(match &changes.limit_note {
            Some(summary) => format!("[Comparison limits · {summary}]\n{text}"),
            None => text.to_owned(),
        })
    }

    fn copy_change_side(
        &self,
        request_id: u64,
        selected: usize,
        side: ChangeSide,
    ) -> Option<String> {
        let state = self.comparison.as_ref()?;
        if state.request_id != request_id || state.selected() != Some(selected) {
            return None;
        }
        state.side_text(side).map(str::to_owned)
    }

    fn comparison_copy(&self, request_id: u64) -> Option<String> {
        let state = self.comparison.as_ref()?;
        // Copy always uses the full bounded snapshot, even in the focused view.
        (state.request_id == request_id && state.ready())
            .then(|| format!("{}\n\n{}", self.title, self.body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::TerminalState;

    fn comparison_body(snapshot: &SessionExportSnapshot) -> Result<String, String> {
        comparison_report(snapshot).map(|report| report.full)
    }

    fn terminal_pair() -> TerminalState {
        let mut terminal = TerminalState::new(80, 12);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07check\r\n");
        terminal.process_input(
            b"\x1b]133;C;cmdline_url=check\x07old\r\n\x1b]133;D;exit_code=1;cwd_url=%2Fwork\x07",
        );
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07check\r\n");
        terminal.process_input(
            b"\x1b]133;C;cmdline_url=check\x07new\r\n\x1b]133;D;exit_code=0;cwd_url=%2Fwork\x07",
        );
        terminal
    }

    fn review_for_output(before: &str, after: &str, partial: bool) -> BlockReview {
        let terminal = terminal_pair();
        let mut snapshot = block_export::snapshot_selected(&terminal, 42, &[0, 1]).unwrap();
        snapshot.blocks[0].command = Some("echo 中文\n@@ -1,1 +1,1 @@\n-fake\n+fake".into());
        snapshot.blocks[0].output = before.into();
        snapshot.blocks[0].output_truncated = partial;
        snapshot.blocks[1].output = after.into();
        let mut review = BlockReview::comparing(42, &[0, 1], 9, ComparisonSource::Selected);
        review.accept_comparison(ComparisonResult {
            session_id: 42,
            ids: vec![0, 1],
            request_id: 9,
            body: comparison_report(&snapshot),
        });
        review
    }

    #[test]
    fn navigation_wraps_and_copies_only_the_selected_change_in_either_view() {
        let gap = "跨行🙂\n".repeat(20);
        let mut review = review_for_output(
            &format!("旧\n{gap}before\n{gap}last\n"),
            &format!("新\n{gap}after\n{gap}end\n"),
            false,
        );
        let report = review.comparison_copy(9).unwrap();
        let state = review.comparison.as_mut().unwrap();
        assert_eq!(state.changes().len(), 3);
        assert!(state.selected().is_none());
        assert!(!state.step(8, false));
        assert!(review.copy_change_text(9, 0).is_none());
        for (previous, index, expected) in [
            (true, 2, "-last\n+end\n"),
            (false, 0, "-旧\n+新\n"),
            (false, 1, "-before\n+after\n"),
            (true, 0, "-旧\n+新\n"),
            (true, 2, "-last\n+end\n"),
        ] {
            let state = review.comparison.as_mut().unwrap();
            assert!(state.step(9, previous));
            assert_eq!(state.selected(), Some(index));
            for _ in 0..2 {
                let state = review.comparison.as_ref().unwrap();
                let active = &state.changes()[index];
                let shown = state.focused_text().unwrap_or(&review.body);
                assert_eq!(&shown[active.removed.start..active.added.end], expected);
                assert_eq!(review.copy_change_text(9, index).as_deref(), Some(expected));
                assert!(review.copy_change_text(8, index).is_none());
                assert!(review.copy_change_text(9, (index + 1) % 3).is_none());
                assert_eq!(review.comparison_copy(9).as_deref(), Some(report.as_str()));
                assert!(review.comparison.as_mut().unwrap().toggle_context(9));
            }
        }
    }

    #[test]
    fn copy_original_sides_ignores_diff_syntax_and_preserves_source_line_endings() {
        use ChangeSide::{After, Before};
        let gap = "相同\n".repeat(20);
        let old = "-old\t\\r\\n\r\n\n+++ heading\n";
        let new = "+new\\path\n--- heading\r\n";
        let mut review = review_for_output(
            &format!("{gap}{old}{gap}最后一行"),
            &format!("{gap}{new}{gap}最后一行\n"),
            false,
        );
        let report = review.comparison_copy(9).unwrap();
        assert!(report.contains("\\ No newline at end of compared text"));
        assert!(review.copy_change_side(9, 0, Before).is_none());
        for (index, left, right) in [(0, old, new), (1, "最后一行", "最后一行\n")] {
            assert!(review.comparison.as_mut().unwrap().step(9, false));
            for _ in 0..2 {
                for (side, expected) in [(Before, left), (After, right)] {
                    assert!(review.comparison.as_ref().unwrap().can_copy_side(side));
                    assert_eq!(
                        review.copy_change_side(9, index, side).as_deref(),
                        Some(expected)
                    );
                    assert!(review.copy_change_side(8, index, side).is_none());
                    assert!(review.copy_change_side(9, 1 - index, side).is_none());
                }
                assert!(review.comparison.as_mut().unwrap().toggle_context(9));
            }
        }
        assert_eq!(review.comparison_copy(9).as_deref(), Some(report.as_str()));
    }

    #[test]
    fn side_shortcuts_require_an_available_side_and_exact_modifiers() {
        use iced::keyboard::{Key, Modifiers};
        use ChangeSide::{After, Before};
        let mut review = review_for_output("\ncommon\n", "common\nadded", false);
        for (selected, digit, side, expected, missing_digit, missing_side) in [
            (0, "1", Before, "\n", "2", After),
            (1, "2", After, "added", "1", Before),
        ] {
            let state = review.comparison.as_mut().unwrap();
            let key = Key::Character(digit.into());
            let missing = Key::Character(missing_digit.into());
            assert!(state.shortcut(&key, Modifiers::ALT, false).is_none());
            assert!(state.step(9, false));
            assert!(state.can_copy_side(side));
            assert!(!state.can_copy_side(missing_side));
            assert!(matches!(
                state.shortcut(&key, Modifiers::ALT, false),
                Some(Message::BlockComparisonCopyChange(target, Some(s)))
                    if target.request_id == 9 && target.index == selected && s == side
            ));
            assert!(state.shortcut(&missing, Modifiers::ALT, false).is_none());
            assert!(state.shortcut(&key, Modifiers::ALT, true).is_none());
            for mods in [
                Modifiers::NONE,
                Modifiers::CTRL,
                Modifiers::ALT | Modifiers::SHIFT,
            ] {
                assert!(state.shortcut(&key, mods, false).is_none());
            }
            assert_eq!(
                review.copy_change_side(9, selected, side).as_deref(),
                Some(expected)
            );
            assert!(review.copy_change_side(9, selected, missing_side).is_none());
        }
    }

    #[test]
    fn unsafe_original_is_never_recovered_from_its_escaped_diff() {
        use ChangeSide::{After, Before};
        for ch in ['\r', '\x1b', '\u{85}', '\u{202e}', '\u{fffd}'] {
            let mut review = review_for_output(&format!("safe\nbad{ch}data"), "clean\ttext", false);
            assert!(review.comparison.as_mut().unwrap().step(9, false));
            assert!(!review.comparison.as_ref().unwrap().can_copy_side(Before));
            assert!(review.copy_change_side(9, 0, Before).is_none());
            assert_eq!(
                review.copy_change_side(9, 0, After).as_deref(),
                Some("clean\ttext")
            );
            assert!(review.copy_change_text(9, 0).is_some());
        }
    }

    #[test]
    fn exact_repeated_line_comparisons_keep_both_original_sides() {
        let before = "a\n".repeat(1025);
        let after = "b\n".repeat(1025);
        let mut review = review_for_output(&before, &after, false);
        let state = review.comparison.as_mut().unwrap();
        assert!(state.step(9, false));
        assert!(!state.limited());
        for (side, expected) in [(ChangeSide::Before, before), (ChangeSide::After, after)] {
            assert!(review.comparison.as_ref().unwrap().can_copy_side(side));
            assert_eq!(review.copy_change_side(9, 0, side), Some(expected));
        }
    }

    #[test]
    fn limited_comparisons_keep_disclosure_instead_of_offering_raw_sides() {
        use jterm_core::output_compare::MAX_INPUT_BYTES;
        for (mut review, warning) in [
            (review_for_output("a", "b", true), "partial captured output"),
            (
                review_for_output("a", &"b".repeat(MAX_INPUT_BYTES + 1), false),
                "partial captured output",
            ),
            (
                review_for_output("a", &"\\".repeat(MAX_INPUT_BYTES), false),
                "display clipped",
            ),
        ] {
            let state = review.comparison.as_mut().unwrap();
            assert!(state.step(9, false));
            for side in [ChangeSide::Before, ChangeSide::After] {
                assert!(review.copy_change_side(9, 0, side).is_none());
                assert!(!review.comparison.as_ref().unwrap().can_copy_side(side));
            }
            assert!(review.copy_change_text(9, 0).unwrap().contains(warning));
        }
    }

    #[test]
    fn shortcut_ownership_requires_a_ready_review_and_exact_modifiers() {
        use iced::keyboard::{key::Named, Key, Modifiers};
        let f7 = Key::Named(Named::F7);
        let copy = Key::Character("c".into());
        let mut review = review_for_output("intro\n", "intro\n插入\n", true);
        let state = review.comparison.as_mut().unwrap();
        assert!(state.shortcut(&copy, Modifiers::CTRL, false).is_none());
        assert!(state.shortcut(&f7, Modifiers::ALT, false).is_none());
        assert!(state.shortcut(&f7, Modifiers::NONE, true).is_none());
        for (mods, prev) in [(Modifiers::NONE, false), (Modifiers::SHIFT, true)] {
            assert!(
                matches!(state.shortcut(&f7, mods, false), Some(Message::BlockComparisonStep(9, direction)) if direction == prev)
            );
        }
        assert!(state.step(9, false));
        assert_eq!(state.position_label(), "1 / 1  ·  Added  ·  After L2 +1");
        assert!(matches!(
            state.shortcut(&copy, Modifiers::CTRL, false),
            Some(Message::BlockComparisonCopyChange(target, None))
                if target.request_id == 9 && target.index == 0
        ));
        assert!(state
            .shortcut(&copy, Modifiers::CTRL | Modifiers::SHIFT, false)
            .is_none());
        let copied = review.copy_change_text(9, 0).unwrap();
        assert!(copied.contains("partial captured output"));
        assert!(copied.ends_with("\n+插入\n"));
        assert!(!copied.contains("intro"));
        for mut review in [
            review_for_output("a", "a", false),
            BlockReview::comparing(42, &[0, 1], 9, ComparisonSource::Selected),
        ] {
            let state = review.comparison.as_mut().unwrap();
            assert!(state.shortcut(&f7, Modifiers::NONE, false).is_none());
            assert!(!state.step(9, true));
            assert!(review.copy_change_text(9, 0).is_none());
        }
    }

    #[test]
    fn filters_use_edit_groups_and_keep_source_ordinals_in_both_views() {
        use ChangeFilter::{Added, All, Removed, Replaced};
        use ChangeSide::{After, Before};
        let gap = "same\n".repeat(18);
        let mut review = review_for_output(
            &format!("old\n{gap}deleted\nalso deleted\nmiddle\nend\nfinish\n"),
            &format!("new\nand new\n{gap}middle\nadded\nend\nsecond\nfinish\n"),
            false,
        );
        let report = review.comparison_copy(9).unwrap();
        let state = review.comparison.as_mut().unwrap();
        assert_eq!(state.filter(), All);
        assert_eq!(ChangeFilter::OPTIONS.map(|f| state.count(f)), [4, 2, 1, 1]);
        assert!(!state.limited());
        assert!(state.target().is_none());
        assert!(!state.set_filter(8, Added));
        assert!(state.set_filter(9, Added));
        assert_eq!(state.selected(), Some(2));
        assert!(state.position_label().starts_with("1 / 2  ·  Added"));
        for (previous, index, line) in [(true, 3, "second\n"), (false, 2, "added\n")] {
            let state = review.comparison.as_mut().unwrap();
            assert!(state.step(9, previous));
            assert_eq!(state.selected(), Some(index));
            let target = state.target().unwrap();
            for _ in 0..2 {
                assert!(review.comparison.as_mut().unwrap().toggle_context(9));
                let state = review.comparison.as_ref().unwrap();
                let change = &state.changes()[index];
                let report = state.focused_text().unwrap_or(&review.body);
                let expected = format!("+{line}");
                assert_eq!(&report[change.added.clone()], expected);
                assert_eq!(review.copy_current_change(&target, None), Some(expected));
                assert_eq!(
                    review.copy_current_change(&target, Some(After)).as_deref(),
                    Some(line)
                );
                assert!(review.copy_current_change(&target, Some(Before)).is_none());
            }
        }
        let state = review.comparison.as_mut().unwrap();
        assert!(state.set_filter(9, Removed));
        assert_eq!(state.selected(), Some(1));
        assert!(state.can_copy_side(Before));
        assert!(!state.can_copy_side(After));
        assert!(state.set_filter(9, Replaced));
        assert_eq!(state.selected(), Some(0));
        assert_eq!(
            state.position_label(),
            "1 / 1  ·  Replaced  ·  Before L1 −1  ·  After L1 +2"
        );
        assert!(state.can_copy_side(Before));
        assert!(state.can_copy_side(After));
        assert_eq!(review.comparison_copy(9).as_deref(), Some(report.as_str()));
    }

    #[test]
    fn filter_changes_retire_old_copies_even_when_the_same_group_survives() {
        use ChangeFilter::{Added, All};
        let mut review = review_for_output("line\nsplit\n", "one\nline\ntwo\nsplit\n", false);
        let state = review.comparison.as_mut().unwrap();
        assert!(state.step(9, true));
        let old = state.target().unwrap();
        assert_eq!(old.index, 1);
        assert!(state.set_filter(9, Added));
        assert_eq!(state.selected(), Some(1));
        let filtered = state.target().unwrap();
        assert!(state.set_filter(9, All));
        assert_eq!(state.selected(), Some(1));
        let current = state.target().unwrap();
        for stale in [old, filtered] {
            assert!(review.copy_current_change(&stale, None).is_none());
            assert!(review
                .copy_current_change(&stale, Some(ChangeSide::After))
                .is_none());
        }
        assert_eq!(
            review.copy_current_change(&current, None).as_deref(),
            Some("+two\n")
        );
        let other = review_for_output("line\nsplit\n", "one\nline\ntwo\nsplit\n", false);
        assert!(other.copy_current_change(&current, None).is_none());
    }

    #[test]
    fn filter_shortcuts_skip_empty_types_and_respect_limits_and_pending_reports() {
        use iced::keyboard::{key::Named, Key, Modifiers};
        use ChangeFilter::{Added, All, Removed, Replaced};
        let f7 = Key::Named(Named::F7);
        let ctrl = Modifiers::CTRL;
        let reverse = ctrl | Modifiers::SHIFT;
        let mut review = review_for_output("gone\nsame\n", "same\nnew\n", true);
        let state = review.comparison.as_mut().unwrap();
        assert!(state.limited());
        assert!(!state.set_filter(9, Replaced));
        assert!(state.shortcut(&f7, ctrl, true).is_none());
        assert!(state.shortcut(&f7, ctrl | Modifiers::ALT, false).is_none());
        for (mods, expected) in [
            (ctrl, Added),
            (ctrl, Removed),
            (ctrl, All),
            (reverse, Removed),
        ] {
            let Some(Message::BlockComparisonFilter(id, filter)) = state.shortcut(&f7, mods, false)
            else {
                panic!("expected a filter action");
            };
            assert_eq!(filter, expected);
            assert!(state.set_filter(id, filter));
        }
        let target = state.target().unwrap();
        assert!(review
            .copy_current_change(&target, None)
            .unwrap()
            .contains("partial captured output"));
        assert!(review
            .copy_current_change(&target, Some(ChangeSide::Before))
            .is_none());
        for mut review in [
            review_for_output("same", "same", false),
            BlockReview::comparing(42, &[0, 1], 9, ComparisonSource::Selected),
        ] {
            let state = review.comparison.as_mut().unwrap();
            assert!(state.shortcut(&f7, ctrl, false).is_none());
            assert!(!state.set_filter(9, Added));
            assert!(state.target().is_none());
        }
    }

    #[test]
    fn focus_is_reversible_and_never_changes_clipboard_contents() {
        let terminal = terminal_pair();
        let mut snapshot = block_export::snapshot_selected(&terminal, 42, &[0, 1]).unwrap();
        let prefix = "same line\n".repeat(30);
        snapshot.blocks[0].output = format!("{prefix}old\n");
        snapshot.blocks[1].output = format!("{prefix}new\n");
        snapshot.blocks[0].output_truncated = true;
        let mut review = BlockReview::comparing(42, &[0, 1], 9, ComparisonSource::Previous);
        assert!(review.comparison_copy(9).is_none());
        review.accept_comparison(ComparisonResult {
            session_id: 42,
            ids: vec![0, 1],
            request_id: 9,
            body: comparison_report(&snapshot),
        });
        let state = review.comparison.as_ref().unwrap();
        let compact = state.focused_text().unwrap();
        assert!(compact.contains("[27 unchanged lines omitted]"));
        assert!(compact.contains("partial captured output"));
        assert!(compact.contains("-old\n+new\n"));
        assert_eq!(compact.matches("same line").count(), 3);
        let full = review.comparison_copy(9).unwrap();
        assert_eq!(full.matches("same line").count(), 30);
        assert!(full.contains("Directory: /work"));
        assert!(full.contains("partial captured output"));
        assert!(review.comparison_copy(8).is_none());
        let state = review.comparison.as_mut().unwrap();
        assert!(!state.toggle_context(8));
        assert!(state.focused_text().is_some());
        assert!(state.toggle_context(9));
        assert!(state.focused_text().is_none());
        assert_eq!(review.comparison_copy(9).as_deref(), Some(full.as_str()));
        assert!(review.comparison.as_mut().unwrap().toggle_context(9));
        assert!(review.comparison.as_ref().unwrap().focused_text().is_some());
    }

    #[test]
    fn stale_or_duplicate_workers_cannot_replace_the_current_report() {
        let mut review = BlockReview::comparing(42, &[0, 1], 9, ComparisonSource::Selected);
        let result = ComparisonResult {
            session_id: 42,
            ids: vec![0, 1],
            request_id: 9,
            body: Err("unavailable".into()),
        };
        let scope = Arc::clone(&review.action_scope);
        for stale in [
            ComparisonResult {
                request_id: 8,
                ..result.clone()
            },
            ComparisonResult {
                session_id: 3,
                ..result.clone()
            },
            ComparisonResult {
                ids: vec![1, 0],
                ..result.clone()
            },
        ] {
            review.accept_comparison(stale);
            assert_ne!(review.body, "unavailable");
        }
        assert!(Arc::ptr_eq(&scope, &review.action_scope));
        review.accept_comparison(result.clone());
        assert!(!Arc::ptr_eq(&scope, &review.action_scope));
        assert_eq!(review.body, "unavailable");
        review.accept_comparison(ComparisonResult {
            body: Ok(ComparisonReport {
                full: "late".into(),
                changes: Changes::default(),
            }),
            ..result
        });
        assert_eq!(review.body, "unavailable");
        assert!(review.comparison_copy(9).is_none());
        assert!(!review.comparison.as_mut().unwrap().toggle_context(9));
    }

    #[test]
    fn compare_real_finalized_snapshots_in_terminal_order_without_touching_sources() {
        let terminal = terminal_pair();
        let before: Vec<_> = terminal
            .command_zones
            .iter()
            .map(|zone| zone.captured_output.clone())
            .collect();
        let snapshot = block_export::snapshot_selected(&terminal, 42, &[1, 0]).unwrap();
        let report = comparison_body(&snapshot).unwrap();
        assert!(
            report.find("Before · block #0").unwrap() < report.find("After · block #1").unwrap()
        );
        assert!(report.contains("-old\n"));
        assert!(report.contains("+new\n"));
        assert!(report.contains("Directory: /work"));
        assert_eq!(
            before,
            terminal
                .command_zones
                .iter()
                .map(|zone| zone.captured_output.clone())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn missing_output_refuses_comparison_and_partial_capture_is_disclosed() {
        let mut terminal = terminal_pair();
        terminal.command_zones[0].captured_output = None;
        terminal.command_zones[0].captured_output_evicted = true;
        let missing = block_export::snapshot_selected(&terminal, 42, &[0, 1]).unwrap();
        assert!(comparison_body(&missing)
            .unwrap_err()
            .contains("not empty output"));
        terminal.command_zones[0].captured_output = Some(("old".into(), true));
        let partial = block_export::snapshot_selected(&terminal, 42, &[0, 1]).unwrap();
        assert!(comparison_body(&partial)
            .unwrap()
            .contains("partial captured output"));
    }

    #[test]
    fn compare_requires_two_distinct_records_and_keeps_empty_capture_valid() {
        let terminal = terminal_pair();
        let mut snapshot = block_export::snapshot_selected(&terminal, 42, &[0, 1]).unwrap();
        snapshot.blocks[0].output.clear();
        snapshot.blocks[1].output.clear();
        assert!(comparison_body(&snapshot)
            .unwrap()
            .contains("are identical"));
        snapshot.blocks[1].id = snapshot.blocks[0].id;
        assert!(comparison_body(&snapshot).is_err());
        snapshot.blocks.pop();
        assert!(comparison_body(&snapshot).is_err());
    }

    #[test]
    fn background_is_not_a_command_but_truncated_command_metadata_is_preserved() {
        let terminal = terminal_pair();
        let mut snapshot = block_export::snapshot_selected(&terminal, 42, &[0, 1]).unwrap();
        snapshot.blocks[0].command = None;
        assert!(comparison_body(&snapshot)
            .unwrap_err()
            .contains("background"));
        snapshot.blocks[0].command_truncated = true;
        let report = comparison_body(&snapshot).unwrap();
        assert!(report.contains("Command unavailable [command truncated]"));
    }
}
