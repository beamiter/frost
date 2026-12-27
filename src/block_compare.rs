//! Read-only command comparison and exact selection export from native Review.

use super::{block_export, block_review, BlockReview, Frost, Message, ToastKind};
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
    Ready {
        compact: Option<Arc<str>>,
        focused: bool,
    },
}

impl ComparisonState {
    pub fn ready(&self) -> bool {
        matches!(self.phase, ComparisonPhase::Ready { .. })
    }

    pub fn context_toggle(&self) -> Option<&'static str> {
        match self.phase {
            ComparisonPhase::Ready {
                compact: Some(_),
                focused,
            } => Some(if focused {
                "Show all lines"
            } else {
                "Focus changes"
            }),
            _ => None,
        }
    }

    pub fn focused_text(&self) -> Option<&str> {
        match &self.phase {
            ComparisonPhase::Ready {
                compact: Some(text),
                focused: true,
            } => Some(text),
            _ => None,
        }
    }

    pub fn toggle_context(&mut self, request_id: u64) -> bool {
        if self.request_id != request_id {
            return false;
        }
        if let ComparisonPhase::Ready {
            compact: Some(_),
            focused,
        } = &mut self.phase
        {
            *focused = !*focused;
            return true;
        }
        false
    }
}

#[derive(Clone, Debug)]
struct ComparisonReport {
    full: String,
    compact: Option<Arc<str>>,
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
    body.push_str(&comparison.summary());
    body.push_str("\n\n");
    // Only the engine's escaped diff is eligible for folding. Keep source
    // metadata, warnings and the original report independent of presentation.
    let compact = crate::comparison_context::compact_diff(&comparison.text)
        .map(|diff| Arc::from(format!("{body}{diff}")));
    body.push_str(&comparison.text);
    Ok(ComparisonReport {
        full: body,
        compact,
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
                state.phase = ComparisonPhase::Ready {
                    focused: report.compact.is_some(),
                    compact: report.compact,
                };
            }
            Err(error) => {
                self.body = error;
                state.phase = ComparisonPhase::Failed;
            }
        }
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
                compact: None,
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
