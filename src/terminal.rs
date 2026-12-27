#[cfg(test)]
use jterm_engine::screen::Charset;
#[cfg(test)]
pub use jterm_engine::HyperlinkId;
#[path = "terminal/native_retraction.rs"]
mod native_retraction;
use jterm_core::screen_replay::{CapturedExecutionSource, RunningExecutionSource};
use jterm_engine::archived_text::{ArchiveAnnotationBuilder, ArchiveAnnotations, ArchiveStyle};
use jterm_engine::command_blocks::{ShellMarkerClock, ShellMarkerPosition};
use jterm_engine::grid::{RegionDirection, StyleFlags};
use jterm_engine::native_rich_text::NativeRichRow;
use jterm_engine::protocol_state::{ProtocolState, TerminalModes};
use jterm_engine::retained_history::RetainedHistory;
use jterm_engine::screen::{ScreenState, VerticalMotion};
use jterm_engine::selection::wide_atomic_selection_columns;
use jterm_engine::titles::FrostTitleState;
use jterm_engine::FrostHyperlinkTable;
mod visible_rows;
pub use visible_rows::RowView;
use visible_rows::VisibleRows;
mod chat_projection;
mod completed_history;
#[cfg(test)]
mod composition_oracles;
mod native_alternate;
mod projection_budget;
#[cfg(test)]
mod selection_copy_oracles;
#[cfg(test)]
mod token_selection_oracles;
pub use projection_budget::ProjectionUnavailable;
#[cfg(test)]
mod frame_adapter_tests;
pub(crate) use chat_projection::CHAT_MIN_INPUT_ROWS;
#[cfg(test)]
mod bounded_parser_tests;
#[cfg(test)]
mod bounded_reflow_tests;
#[cfg(all(test, target_os = "linux"))]
mod chat_pty_tests;
#[cfg(test)]
mod cli_scope_tests;
#[cfg(test)]
mod color_oracles;
#[cfg(test)]
mod display_erase_dispatch_oracles;
#[cfg(test)]
mod display_erase_oracles;
#[cfg(test)]
mod grid_parity_tests;
#[cfg(test)]
mod line_selection_tests;
#[cfg(test)]
mod mode_command_oracles;
#[cfg(test)]
mod mouse_reporting_tests;
#[cfg(test)]
mod native_alternate_oracles;
#[cfg(test)]
mod parser_oracle_tests;
#[cfg(test)]
mod print_write_oracles;
#[cfg(test)]
mod projection_properties;
#[cfg(test)]
mod projection_state_properties;
#[cfg(test)]
mod region_ops_oracles;
#[cfg(test)]
mod replay_frame_debug;
#[cfg(test)]
mod replay_state;
#[cfg(test)]
mod title_oracles;

pub(crate) use jterm_engine::grid::SearchLine;
use jterm_engine::parser::{
    Parser, ParserLimits, ParserProfile, PendingKind, RejectReason, StringKind,
};
use jterm_engine::WrapMargin;
pub use jterm_engine::{
    Color, CursorShape, RawRowId, ScrollbackLine, TerminalCell, TerminalGrid, UnderlineStyle,
};

use crate::kitty_graphics::{
    alternate_anchor_row, KittyGraphicsState, KittyImage, KittyPlacement, PlacementPosition,
};
use base64::Engine;
use jterm_core::click_cursor;
use smallvec::SmallVec;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

#[cfg(test)]
thread_local! {
    static PROJECTED_HISTORY_DECOMPRESS_COUNT: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
    /// Bytes of encoded cell records inspected while answering layout queries.
    /// Cached layouts keep this at zero regardless of history depth.
    static PROJECTED_HISTORY_LAYOUT_BYTE_SCAN_COUNT: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
    static PROJECTION_HISTORY_LAYOUT_ROWS: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
    static PROJECTION_PLAN_BUILD_COUNT: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
    /// Actual rows and source slices visited by viewport materialization.
    static PROJECTION_MATERIALIZED_ROWS: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
    static PROJECTION_MATERIALIZED_SLICES: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
    /// Times a row trim or reflow rescanned `finished_output_provenance`
    /// against the whole zone deque. Trims that evict no zone keep this at
    /// zero regardless of how many zones or provenance entries are retained.
    static PROVENANCE_ORPHAN_SCAN_COUNT: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
    /// Times the retained command zones were walked to rebase their absolute
    /// row anchors after a scrollback trim. Past the scrollback cap this used
    /// to be once per scrolled LINE; it is now once per ingest batch.
    static ZONE_REBASE_SCAN_COUNT: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
}

/// Whether a cell is styled the way shells paint an inline suggestion.
///
/// There is no protocol for "this text is a preview", only a convention, and
/// the convention is a muted grey: `jsh` prints its suggestion in ANSI colour 8
/// (`ESC[38;5;8m`), zsh-autosuggestions defaults to the same colour, and `dim`
/// (SGR 2) is the other spelling. Being wrong in the permissive direction
/// accepts text the user never typed, so a cell that merely *might* be a
/// suggestion is treated as one — the cost is that a click cannot place the
/// cursor inside genuinely grey text, which is a click that does nothing.
fn is_inline_suggestion_cell(cell: &TerminalCell) -> bool {
    cell.flags.dim() || matches!(cell.foreground, Color::Indexed(8) | Color::BrightBlack)
}

const XTERM_VERSION_RESPONSE: &[u8] = b"\x1bP>|VTE(7802)\x1b\\";
const MAX_TERMINAL_TITLE_CHARS: usize = 256;
#[cfg(test)]
use jterm_engine::{MAX_FROST_OSC8_ID_BYTES as MAX_OSC8_ID_BYTES, MAX_OSC8_URI_BYTES};
/// Strict per-string payload cap, for complete and fragmented reads alike.
/// A possible trailing ST prefix adds one retained byte; diagnostic snapshots
/// also include the two-byte introducer. Oversize strings discard until ST,
/// OSC BEL or CAN/SUB; embedded escapes cannot execute during discard.
/// CSI has its own fixed bound; ESC intermediates are limited to eight bytes.
const MAX_PENDING_ESCAPE: usize = 1 << 20; // 1 MiB, unchanged from legacy.
pub const MAX_TERMINAL_COLS: usize = 1024;
pub const MAX_TERMINAL_ROWS: usize = 512;
pub use jterm_engine::colors::DynamicColorPalette;
use jterm_engine::colors::DynamicColorState;

/// String Terminator (`ESC \`) and BEL: the two ways an OSC packet ends.
use jterm_engine::osc::ST as OSC_ST;

/// Default foreground, background and cursor colours of the host theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DefaultColors {
    fg: (u8, u8, u8),
    bg: (u8, u8, u8),
    cursor: (u8, u8, u8),
}

impl DefaultColors {
    /// What colour queries reported before the host pushes its theme in.
    const FALLBACK: Self = Self {
        fg: (255, 255, 255),
        bg: (0, 0, 0),
        cursor: (255, 255, 255),
    };
}

pub fn clamp_terminal_dimensions(cols: usize, rows: usize) -> (usize, usize) {
    (
        cols.clamp(1, MAX_TERMINAL_COLS),
        rows.clamp(1, MAX_TERMINAL_ROWS),
    )
}

/// Allocation-free geometry needed to plan a projected history document.
///
/// `active_len` is exactly the prefix retained by P0's
/// `TerminalState::strip_trailing_blanks` history reflow. This intentionally
/// differs from compression: foreground/style-only trailing blanks are
/// structural padding here, while a non-default background remains content.
/// Wide continuation columns are the only per-cell facts reflow additionally
/// needs in order to avoid splitting a glyph.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // P1 plan core; consumer wiring lands in the collapse slice.
struct RawRowLayout {
    absolute_row: usize,
    raw_row: RawRowId,
    active_len: usize,
    wide_continuations: SmallVec<[usize; 2]>,
    wrapped: bool,
    uncertain_file_boundary: bool,
}

impl RawRowLayout {
    /// Build layout metadata for a live-grid row. Unlike scrollback, the grid
    /// is already resident, so this is a borrowed scan with no cell cloning.
    #[allow(dead_code)] // P1 plan core; consumer wiring lands in the collapse slice.
    fn from_cells(
        cells: &[TerminalCell],
        wrapped: bool,
        absolute_row: usize,
        raw_row: RawRowId,
    ) -> Self {
        let mut active_len = cells.len();
        while active_len > 0 && cells[active_len - 1].is_reflow_trimmable_blank() {
            active_len -= 1;
        }
        let wide_continuations = cells[..active_len]
            .iter()
            .enumerate()
            .filter_map(|(col, cell)| cell.flags.wide_continuation().then_some(col))
            .collect();
        Self {
            absolute_row,
            raw_row,
            active_len,
            wide_continuations,
            wrapped,
            uncertain_file_boundary: false,
        }
    }
}

fn decompress_history_row(line: &ScrollbackLine) -> Vec<TerminalCell> {
    #[cfg(test)]
    PROJECTED_HISTORY_DECOMPRESS_COUNT.with(|count| count.set(count.get() + 1));
    line.decompress()
}

#[cfg(test)]
thread_local! { pub(crate) static FIND_SOURCE_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RetainedFindWindow {
    pub start: usize,
    pub end: usize,
    pub total_rows: usize,
    pub source_bytes_upper: usize,
    pub rows_visited: usize,
}
impl RetainedFindWindow {
    pub fn partial(&self) -> bool {
        self.rows() < self.total_rows
    }
    pub fn rows(&self) -> usize {
        self.end - self.start
    }
}

pub(crate) enum FindLine<'a> {
    Scalar(SearchLine<'a>),
    Rich(NativeRichRow<'a>),
}

impl<'a> From<SearchLine<'a>> for FindLine<'a> {
    fn from(line: SearchLine<'a>) -> Self {
        Self::Scalar(line)
    }
}

pub(crate) fn search_history_row(line: &ScrollbackLine) -> SearchLine<'_> {
    #[cfg(test)]
    FIND_SOURCE_ROWS.with(|count| count.set(count.get() + 1));
    SearchLine::from_retained(line, 4096)
}

fn history_row_layout(line: &ScrollbackLine, absolute_row: usize) -> RawRowLayout {
    #[cfg(test)]
    PROJECTION_HISTORY_LAYOUT_ROWS.with(|count| count.set(count.get() + 1));
    RawRowLayout {
        absolute_row,
        raw_row: line.raw_row_id(),
        active_len: line.reference_content_len(),
        wide_continuations: line
            .reflow_wide_continuations()
            .iter()
            .copied()
            .map(usize::from)
            .collect(),
        wrapped: line.is_wrapped,
        uncertain_file_boundary: line.has_uncertain_reference_boundary(),
    }
}

const _: () = assert!(std::mem::size_of::<TerminalCell>() == 16);
#[cfg(test)]
type OriginalVisibleCellsCache = (
    u64,
    usize,
    std::sync::Arc<Vec<Vec<TerminalCell>>>,
    Option<std::sync::Arc<ProjectedProvenance>>,
);
type VisibleCellsCache = (
    u64,
    usize,
    std::sync::Arc<VisibleRows>,
    Option<std::sync::Arc<ProjectedProvenance>>,
);

/// Stable raw provenance of one displayed cell.
///
/// Wide-character continuation cells retain their own raw column. Synthetic
/// padding has no origin and therefore cannot accidentally target a raw cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RawCellOrigin {
    pub row: RawRowId,
    pub col: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectedRawCellLocation {
    Visible(ViewportCell),
    Hidden { zone_id: u64 },
    Retained,
    Unmapped,
}

/// A cell coordinate in the currently projected viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ViewportCell {
    pub row: usize,
    pub col: usize,
}

/// Revisions of the raw sources used to build a projected viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ProjectionSourceRevision {
    pub grid: u64,
    pub history: u64,
    pub row_identity: u64,
    pub alternate_screen: bool,
}

/// Whether semantic history projection is eligible for this snapshot. P0's
/// cell output is identical in both modes, but the distinction is part of the
/// cache contract so disabling Block Mode or entering alt screen can never
/// reuse a future transformed projection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProjectionMode {
    Identity,
    Transformed,
    Bypass,
}

/// Stable boundary in the retained raw terminal document. `col` is allowed
/// to equal the physical row width when the boundary is end-exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RawCellBoundary {
    pub row: RawRowId,
    pub col: usize,
}

/// Exact retained output range for one finalized command zone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FinishedOutputRange {
    pub zone_id: u64,
    pub start: RawCellBoundary,
    pub end: RawCellBoundary,
}

/// Identity of a synthetic collapse row within one policy revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(dead_code)] // Stage A contract; renderer wiring lands in the next slice.
pub struct SyntheticRowKey {
    pub zone_id: u64,
    pub policy_revision: u64,
}

/// Provenance class for one projected document row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(dead_code)] // Stage A contract; renderer wiring lands in the next slice.
pub enum ProjectedRowKind {
    Raw,
    Padding,
    /// Host-owned whitespace before a proven semantic boundary. No raw cells.
    BlockSpacer {
        next: RawRowId,
    },
    BlockChrome {
        boundary: ChromeBoundary,
        line: usize,
    },
    CollapsedSummary {
        key: SyntheticRowKey,
        hidden_range: FinishedOutputRange,
        hidden_display_rows: usize,
    },
}

/// Native chrome is projected whitespace with no terminal-cell provenance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChromeKind {
    Header { zone_id: u64 },
    Organism,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ChromeBoundary {
    pub next: RawRowId,
    pub kind: ChromeKind,
    pub rows: usize,
}

/// One contiguous piece of a physical raw row referenced by a planned
/// display row. The plan deliberately carries geometry only: terminal cells
/// remain compressed in scrollback (or resident in the live grid) until a
/// viewport slice actually needs to materialize them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // P1 plan core; consumer wiring lands in the collapse slice.
struct RawSliceSource {
    absolute_row: usize,
    col_start: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // P1 plan core; consumer wiring lands in the collapse slice.
struct RawSliceOrigin {
    row: RawRowId,
    col_start: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // P1 plan core; consumer wiring lands in the collapse slice.
struct RawSlice {
    view_col_start: usize,
    source: RawSliceSource,
    origin: Option<RawSliceOrigin>,
    len: usize,
    narrow_wide_body: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // P1 plan core; consumer wiring lands in the collapse slice.
struct ProjectionPlanRow {
    raw_slices: SmallVec<[RawSlice; 2]>,
    row_source: Option<RowSource>,
    wrapped: bool,
    kind: ProjectedRowKind,
    archived_file: Option<ArchivedFileRow>,
}

/// Source logical row and its piece in the reflowed display. A card may
/// insert chrome between pieces without changing their source identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ArchivedFileRow {
    group: RawRowId,
    part: usize,
    synthetic_gap: bool,
    blocked: bool,
}

/// Snapshot-local placement of one physical raw row in the planned document.
/// Rows that are structurally elided by reflow remain present with no view
/// bounds; collapse resolution must then fail closed instead of guessing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // P1 plan core; consumer wiring lands in the next slice.
struct RawRowPlacement {
    absolute_row: usize,
    raw_row: RawRowId,
    first_view_row: Option<usize>,
    last_view_row: Option<usize>,
}

/// Allocation-light geometry for the complete projected document. This is
/// built before viewport slicing and contains no `TerminalCell` vectors.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // P1 plan core; consumer wiring lands in the collapse slice.
struct ProjectionPlan {
    cols: usize,
    rows: Vec<ProjectionPlanRow>,
    raw_rows: Vec<RawRowPlacement>,
    raw_slice_count: usize,
    spacer_count: usize,
    policy_revision: u64,
    effective_collapsed: BTreeSet<u64>,
    resolved_collapses: Vec<ResolvedCollapse>,
    plan_revision: u64,
    chat_rows: Vec<crate::chat_mode::ChatRow>,
    chat_dock_start: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResolvedCollapse {
    range: FinishedOutputRange,
    start_absolute: usize,
    end_absolute: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HideSegment {
    collapse: usize,
    view_start: usize,
    view_end: usize,
}

#[allow(dead_code)] // P1 plan core; consumer wiring lands in the collapse slice.
/// Per-group scratch reused across a whole plan build.
///
/// The group geometry is discarded as soon as the group's rows are emitted, so
/// it does not need to be a fresh allocation each time — and an unwrapped
/// history row forms a group by itself, which made this two `Vec` allocations
/// for every row of scrollback on every rebuild.
#[derive(Default)]
struct GroupScratch {
    logical_sources: Vec<(usize, RawSlice)>,
    logical_wide_continuations: Vec<usize>,
}

impl ProjectionPlan {
    fn identity(
        history_layouts: impl IntoIterator<Item = RawRowLayout>,
        grid_layouts: impl IntoIterator<Item = RawRowLayout>,
        cols: usize,
    ) -> Self {
        debug_assert!(cols > 0);
        // Consume the layouts as streams and build `raw_rows` in the same
        // walk. Collecting them first, then cloning each one out again, and
        // then re-walking both to derive placements cost three passes and two
        // document-sized vectors per rebuild — and this whole function runs
        // once per appended output line while any block is collapsed.
        let history_layouts = history_layouts.into_iter();
        let grid_layouts = grid_layouts.into_iter();
        let hint = history_layouts
            .size_hint()
            .0
            .saturating_add(grid_layouts.size_hint().0);
        let mut rows = Vec::with_capacity(hint);
        let mut raw_rows = Vec::with_capacity(hint);
        let mut group = Vec::new();
        // Reused across every group instead of allocated per group: a plain
        // history row is its own group, so this was two allocations per row.
        let mut scratch = GroupScratch::default();
        let placement = |layout: &RawRowLayout| RawRowPlacement {
            absolute_row: layout.absolute_row,
            raw_row: layout.raw_row,
            first_view_row: None,
            last_view_row: None,
        };

        // History is a reflowable logical document. The live grid is already
        // at display width and P0 appends each physical row without joining it
        // to a trailing wrapped scrollback row (or to adjacent grid rows).
        for layout in history_layouts {
            raw_rows.push(placement(&layout));
            let wrapped = layout.wrapped;
            group.push(layout);
            if !wrapped {
                Self::append_identity_group(&mut rows, &group, cols, &mut scratch);
                group.clear();
            }
        }
        // A historical line whose end has not reached the archive can leave
        // an independently painted live suffix. It is still a file fragment.
        let mut incomplete = None;
        if !group.is_empty() {
            Self::append_identity_group(&mut rows, &group, cols, &mut scratch);
            incomplete = rows.last().and_then(|row| row.archived_file);
        }
        for layout in grid_layouts {
            let wrapped = layout.wrapped;
            raw_rows.push(placement(&layout));
            Self::append_grid_row(&mut rows, layout, cols);
            if let Some(previous) = incomplete {
                let next = ArchivedFileRow {
                    part: previous.part + 1,
                    synthetic_gap: false,
                    ..previous
                };
                rows.last_mut().unwrap().archived_file = Some(next);
                incomplete = wrapped.then_some(next);
            }
        }

        let raw_slice_count = rows.iter().map(|row| row.raw_slices.len()).sum();
        let mut plan = Self {
            cols,
            rows,
            raw_rows,
            raw_slice_count,
            spacer_count: 0,
            policy_revision: 0,
            effective_collapsed: BTreeSet::new(),
            resolved_collapses: Vec::new(),
            plan_revision: 0,
            chat_rows: Vec::new(),
            chat_dock_start: None,
        };
        plan.rebuild_raw_row_placements();
        plan
    }

    fn append_grid_row(output: &mut Vec<ProjectionPlanRow>, layout: RawRowLayout, cols: usize) {
        let row_source = layout.raw_row.is_tracked().then_some(RowSource {
            raw_row: layout.raw_row,
            raw_absolute_row: layout.absolute_row,
        });
        let raw_slices = std::iter::once(RawSlice {
            view_col_start: 0,
            source: RawSliceSource {
                absolute_row: layout.absolute_row,
                col_start: 0,
            },
            origin: layout.raw_row.is_tracked().then_some(RawSliceOrigin {
                row: layout.raw_row,
                col_start: 0,
            }),
            // P0 live-grid provenance covers every physical cell,
            // including default trailing blanks. Those are raw cells,
            // unlike padding introduced by history reflow.
            len: cols,
            narrow_wide_body: false,
        })
        .collect();
        output.push(ProjectionPlanRow {
            raw_slices,
            row_source,
            wrapped: layout.wrapped,
            kind: ProjectedRowKind::Raw,
            archived_file: None,
        });
    }

    fn append_identity_group(
        output: &mut Vec<ProjectionPlanRow>,
        group: &[RawRowLayout],
        cols: usize,
        scratch: &mut GroupScratch,
    ) {
        let group_first_source = group.first().and_then(|layout| {
            layout.raw_row.is_tracked().then_some(RowSource {
                raw_row: layout.raw_row,
                raw_absolute_row: layout.absolute_row,
            })
        });
        let logical_len = group
            .iter()
            .fold(0usize, |len, layout| len.saturating_add(layout.active_len));
        let first = &group[0];
        let incomplete = group.last().is_some_and(|line| line.wrapped);
        let uncertain = group.iter().any(|line| line.uncertain_file_boundary);
        let archived =
            (first.wrapped || logical_len > cols || uncertain).then_some(ArchivedFileRow {
                group: first.raw_row,
                part: 0,
                synthetic_gap: false,
                blocked: incomplete || uncertain || !first.raw_row.is_tracked(),
            });
        let first_part = output.len();
        if logical_len == 0 {
            output.push(ProjectionPlanRow {
                raw_slices: SmallVec::new(),
                row_source: group_first_source,
                wrapped: false,
                kind: ProjectedRowKind::Raw,
                archived_file: archived,
            });
            return;
        }

        if cols == 1 {
            let group_start = output.len();
            for layout in group {
                let mut continuation = layout.wide_continuations.iter().copied().peekable();
                for raw_col in 0..layout.active_len {
                    if continuation.peek().copied() == Some(raw_col) {
                        continuation.next();
                        continue;
                    }
                    let raw_slice = RawSlice {
                        view_col_start: 0,
                        source: RawSliceSource {
                            absolute_row: layout.absolute_row,
                            col_start: raw_col,
                        },
                        origin: layout.raw_row.is_tracked().then_some(RawSliceOrigin {
                            row: layout.raw_row,
                            col_start: raw_col,
                        }),
                        len: 1,
                        narrow_wide_body: layout
                            .wide_continuations
                            .binary_search(&(raw_col.saturating_add(1)))
                            .is_ok(),
                    };
                    output.push(ProjectionPlanRow {
                        raw_slices: std::iter::once(raw_slice).collect(),
                        row_source: raw_slice.origin.map(|origin| RowSource {
                            raw_row: origin.row,
                            raw_absolute_row: raw_slice.source.absolute_row,
                        }),
                        wrapped: true,
                        kind: ProjectedRowKind::Raw,
                        archived_file: archived.map(|row| ArchivedFileRow {
                            part: output.len() - first_part,
                            ..row
                        }),
                    });
                }
            }
            if let Some(last) = output
                .get_mut(group_start..)
                .and_then(|rows| rows.last_mut())
            {
                last.wrapped = false;
            }
            return;
        }

        // Temporary source geometry is linear in physical rows / wide glyphs
        // and is discarded once the plan has been emitted. Keeping cursors in
        // both vectors makes planning O(source rows + planned rows + slices).
        let GroupScratch {
            logical_sources,
            logical_wide_continuations,
        } = scratch;
        logical_sources.clear();
        logical_wide_continuations.clear();
        let mut source_start = 0usize;
        for layout in group {
            logical_wide_continuations.extend(
                layout
                    .wide_continuations
                    .iter()
                    .map(|raw_col| source_start.saturating_add(*raw_col)),
            );
            if layout.active_len > 0 {
                logical_sources.push((
                    source_start,
                    RawSlice {
                        view_col_start: 0,
                        source: RawSliceSource {
                            absolute_row: layout.absolute_row,
                            col_start: 0,
                        },
                        origin: layout.raw_row.is_tracked().then_some(RawSliceOrigin {
                            row: layout.raw_row,
                            col_start: 0,
                        }),
                        len: layout.active_len,
                        narrow_wide_body: false,
                    },
                ));
            }
            source_start = source_start.saturating_add(layout.active_len);
        }

        let mut logical_offset = 0usize;
        let mut source_cursor = 0usize;
        let mut wide_cursor = 0usize;
        while logical_offset < logical_len {
            let mut end = logical_offset.saturating_add(cols).min(logical_len);
            while logical_wide_continuations
                .get(wide_cursor)
                .is_some_and(|position| *position < end)
            {
                wide_cursor += 1;
            }
            let synthetic_gap = end < logical_len
                && logical_wide_continuations.get(wide_cursor).copied() == Some(end);
            if synthetic_gap {
                end -= 1;
            }
            while let Some((start, slice)) = logical_sources.get(source_cursor) {
                if start.saturating_add(slice.len) > logical_offset {
                    break;
                }
                source_cursor += 1;
            }
            let mut raw_slices: SmallVec<[RawSlice; 2]> = SmallVec::new();
            for (start, slice) in logical_sources[source_cursor..].iter().copied() {
                if start >= end {
                    break;
                }
                let source_end = start.saturating_add(slice.len);
                let overlap_start = start.max(logical_offset);
                let overlap_end = source_end.min(end);
                if overlap_start < overlap_end {
                    raw_slices.push(RawSlice {
                        view_col_start: overlap_start - logical_offset,
                        source: RawSliceSource {
                            absolute_row: slice.source.absolute_row,
                            col_start: slice.source.col_start + overlap_start - start,
                        },
                        origin: slice.origin.map(|origin| RawSliceOrigin {
                            row: origin.row,
                            col_start: origin.col_start + overlap_start - start,
                        }),
                        len: overlap_end - overlap_start,
                        narrow_wide_body: false,
                    });
                }
            }
            let row_source = raw_slices.iter().find_map(|slice| {
                slice.origin.map(|origin| RowSource {
                    raw_row: origin.row,
                    raw_absolute_row: slice.source.absolute_row,
                })
            });
            output.push(ProjectionPlanRow {
                raw_slices,
                row_source,
                wrapped: end < logical_len,
                kind: ProjectedRowKind::Raw,
                archived_file: archived.map(|row| ArchivedFileRow {
                    part: output.len() - first_part,
                    synthetic_gap,
                    ..row
                }),
            });
            logical_offset = end;
        }
    }

    fn retain_source_suffix(&mut self, floor: usize) {
        for row in &mut self.rows {
            let slices = row.raw_slices.len();
            row.raw_slices
                .retain(|slice| slice.source.absolute_row >= floor);
            if let Some(archive) = &mut row.archived_file {
                archive.blocked |= row.raw_slices.len() != slices;
            }
            row.row_source = row
                .row_source
                .filter(|source| source.raw_absolute_row >= floor);
        }
        let retained_start = self
            .rows
            .iter()
            .position(|row| !row.raw_slices.is_empty() || row.row_source.is_some())
            .unwrap_or(self.rows.len());
        self.rows.drain(..retained_start);
        self.raw_slice_count = self.rows.iter().map(|row| row.raw_slices.len()).sum();
        self.rebuild_raw_row_placements();
    }

    fn rebuild_raw_row_placements(&mut self) {
        for placement in &mut self.raw_rows {
            placement.first_view_row = None;
            placement.last_view_row = None;
        }
        for (view_row, row) in self.rows.iter().enumerate() {
            for absolute_row in row
                .raw_slices
                .iter()
                .map(|slice| slice.source.absolute_row)
                .chain(
                    row.row_source
                        .into_iter()
                        .map(|source| source.raw_absolute_row),
                )
            {
                let Some(placement) = self.raw_rows.get_mut(absolute_row) else {
                    continue;
                };
                if placement.absolute_row != absolute_row {
                    continue;
                }
                placement.first_view_row = Some(
                    placement
                        .first_view_row
                        .map_or(view_row, |first| first.min(view_row)),
                );
                placement.last_view_row = Some(
                    placement
                        .last_view_row
                        .map_or(view_row, |last| last.max(view_row)),
                );
            }
        }
    }

    fn clipped_slices(
        row: &ProjectionPlanRow,
        view_start: usize,
        view_end: usize,
    ) -> SmallVec<[RawSlice; 2]> {
        row.raw_slices
            .iter()
            .filter_map(|slice| {
                let slice_start = slice.view_col_start;
                let slice_end = slice_start.saturating_add(slice.len);
                let overlap_start = slice_start.max(view_start);
                let overlap_end = slice_end.min(view_end);
                (overlap_start < overlap_end).then(|| {
                    let delta = overlap_start - slice_start;
                    RawSlice {
                        view_col_start: overlap_start,
                        source: RawSliceSource {
                            absolute_row: slice.source.absolute_row,
                            col_start: slice.source.col_start + delta,
                        },
                        origin: slice.origin.map(|origin| RawSliceOrigin {
                            row: origin.row,
                            col_start: origin.col_start + delta,
                        }),
                        len: overlap_end - overlap_start,
                        narrow_wide_body: slice.narrow_wide_body,
                    }
                })
            })
            .collect()
    }

    fn push_raw_fragment(
        output: &mut Vec<ProjectionPlanRow>,
        slices: SmallVec<[RawSlice; 2]>,
        wrapped: bool,
        archived_file: Option<ArchivedFileRow>,
    ) {
        if slices.is_empty() {
            return;
        }
        let row_source = slices.iter().find_map(|slice| {
            slice.origin.map(|origin| RowSource {
                raw_row: origin.row,
                raw_absolute_row: slice.source.absolute_row,
            })
        });
        output.push(ProjectionPlanRow {
            raw_slices: slices,
            row_source,
            wrapped,
            kind: ProjectedRowKind::Raw,
            archived_file: archived_file.map(|row| ArchivedFileRow {
                blocked: true,
                ..row
            }),
        });
    }

    /// Apply already validated, non-overlapping collapse ranges to the full
    /// identity document. No cells are materialized: slices continue to point
    /// at compressed history or the resident live grid.
    fn splice_collapses(mut self, collapses: &[ResolvedCollapse], policy_revision: u64) -> Self {
        if collapses.is_empty() {
            self.policy_revision = policy_revision;
            return self;
        }

        let raw_count = self.raw_rows.len();
        let mut owners_by_raw: Vec<SmallVec<[usize; 2]>> =
            (0..raw_count).map(|_| SmallVec::new()).collect();
        for (index, collapse) in collapses.iter().enumerate() {
            for absolute_row in collapse.start_absolute..=collapse.end_absolute {
                if let Some(owners) = owners_by_raw.get_mut(absolute_row) {
                    owners.push(index);
                }
            }
        }
        let mut owner_cursors = vec![0usize; raw_count];

        let mut row_segments: Vec<SmallVec<[HideSegment; 2]>> = Vec::with_capacity(self.rows.len());
        let mut hidden_display_rows = vec![0usize; collapses.len()];
        for row in &self.rows {
            let mut segments: SmallVec<[HideSegment; 2]> = SmallVec::new();
            for slice in &row.raw_slices {
                let Some(owners) = owners_by_raw.get(slice.source.absolute_row) else {
                    continue;
                };
                let slice_start = slice.source.col_start;
                let slice_end = slice_start.saturating_add(slice.len);
                let cursor = &mut owner_cursors[slice.source.absolute_row];
                while let Some(collapse_index) = owners.get(*cursor).copied() {
                    let collapse = collapses[collapse_index];
                    let raw_end = if slice.source.absolute_row == collapse.end_absolute {
                        collapse.range.end.col
                    } else {
                        usize::MAX
                    };
                    if raw_end > slice_start {
                        break;
                    }
                    *cursor += 1;
                }
                let mut owner_index = *cursor;
                while let Some(collapse_index) = owners.get(owner_index).copied() {
                    let collapse = collapses[collapse_index];
                    let raw_start = if slice.source.absolute_row == collapse.start_absolute {
                        collapse.range.start.col
                    } else {
                        0
                    };
                    if raw_start >= slice_end {
                        break;
                    }
                    let raw_end = if slice.source.absolute_row == collapse.end_absolute {
                        collapse.range.end.col
                    } else {
                        usize::MAX
                    };
                    let overlap_start = slice_start.max(raw_start);
                    let overlap_end = slice_end.min(raw_end);
                    if overlap_start < overlap_end {
                        segments.push(HideSegment {
                            collapse: collapse_index,
                            view_start: slice.view_col_start + overlap_start - slice_start,
                            view_end: slice.view_col_start + overlap_end - slice_start,
                        });
                    }
                    if raw_end <= slice_end {
                        owner_index += 1;
                        *cursor = owner_index;
                    } else {
                        break;
                    }
                }
            }

            // A fully blank history line has row provenance but no cell span.
            // Hiding it still changes the projected document by one row.
            if segments.is_empty() && row.raw_slices.is_empty() {
                if let Some(source) = row.row_source {
                    if let Some(owners) = owners_by_raw.get(source.raw_absolute_row) {
                        for collapse_index in owners.iter().copied() {
                            segments.push(HideSegment {
                                collapse: collapse_index,
                                view_start: 0,
                                view_end: self.cols,
                            });
                        }
                    }
                }
            }

            let mut merged: SmallVec<[HideSegment; 2]> = SmallVec::new();
            for segment in segments {
                debug_assert!(merged.last().is_none_or(|previous| {
                    (previous.view_start, previous.collapse)
                        <= (segment.view_start, segment.collapse)
                }));
                if let Some(previous) = merged.last_mut() {
                    if previous.collapse == segment.collapse
                        && segment.view_start <= previous.view_end
                    {
                        previous.view_end = previous.view_end.max(segment.view_end);
                        continue;
                    }
                }
                merged.push(segment);
            }
            let mut last_counted = None;
            for collapse_index in merged.iter().map(|segment| segment.collapse) {
                if last_counted != Some(collapse_index) {
                    hidden_display_rows[collapse_index] =
                        hidden_display_rows[collapse_index].saturating_add(1);
                    last_counted = Some(collapse_index);
                }
            }
            row_segments.push(merged);
        }

        let effective: Vec<bool> = hidden_display_rows
            .iter()
            .map(|hidden_rows| *hidden_rows > 0)
            .collect();
        let mut summary_emitted = vec![false; collapses.len()];
        let mut output = Vec::with_capacity(
            self.rows
                .len()
                .saturating_add(effective.iter().filter(|value| **value).count()),
        );
        for (row, segments) in self.rows.iter().zip(row_segments) {
            let segments: SmallVec<[HideSegment; 2]> = segments
                .into_iter()
                .filter(|segment| effective[segment.collapse])
                .collect();
            if segments.is_empty() {
                output.push(row.clone());
                continue;
            }

            let mut cursor = 0usize;
            for segment in segments {
                Self::push_raw_fragment(
                    &mut output,
                    Self::clipped_slices(row, cursor, segment.view_start),
                    false,
                    row.archived_file,
                );
                if !summary_emitted[segment.collapse] {
                    let collapse = collapses[segment.collapse];
                    output.push(ProjectionPlanRow {
                        raw_slices: SmallVec::new(),
                        row_source: None,
                        wrapped: false,
                        archived_file: None,
                        kind: ProjectedRowKind::CollapsedSummary {
                            key: SyntheticRowKey {
                                zone_id: collapse.range.zone_id,
                                policy_revision,
                            },
                            hidden_range: collapse.range,
                            hidden_display_rows: hidden_display_rows[segment.collapse],
                        },
                    });
                    summary_emitted[segment.collapse] = true;
                }
                cursor = cursor.max(segment.view_end);
            }
            Self::push_raw_fragment(
                &mut output,
                Self::clipped_slices(row, cursor, self.cols),
                row.wrapped,
                row.archived_file,
            );
        }

        self.rows = output;
        self.raw_slice_count = self.rows.iter().map(|row| row.raw_slices.len()).sum();
        self.policy_revision = policy_revision;
        self.effective_collapsed = collapses
            .iter()
            .enumerate()
            .filter_map(|(index, collapse)| effective[index].then_some(collapse.range.zone_id))
            .collect();
        self.resolved_collapses = collapses
            .iter()
            .enumerate()
            .filter_map(|(index, collapse)| effective[index].then_some(*collapse))
            .collect();
        self.rebuild_raw_row_placements();
        self
    }

    /// Insert whitespace only at a standalone raw-row start after collapse.
    /// No source slices are split, stretched, deleted or assigned to the gap.
    fn splice_block_spacing(self, boundaries: &[RawRowId]) -> Self {
        self.splice_block_spacing_after(boundaries, false)
    }

    fn splice_block_spacing_after(mut self, boundaries: &[RawRowId], has_prefix: bool) -> Self {
        if boundaries.is_empty() {
            return self;
        }
        let boundaries: BTreeSet<_> = boundaries.iter().copied().collect();
        let mut output = Vec::with_capacity(self.rows.len() + boundaries.len());
        let mut emitted = BTreeSet::new();
        for row in self.rows {
            if let Some(source) = row.row_source {
                let next = source.raw_row;
                let standalone_start = row.kind == ProjectedRowKind::Raw
                    && boundaries.contains(&next)
                    && !emitted.contains(&next)
                    && row.raw_slices.first().is_none_or(|slice| {
                        slice.view_col_start == 0 && slice.source.col_start == 0
                    })
                    && row
                        .raw_slices
                        .iter()
                        .all(|slice| slice.origin.is_some_and(|origin| origin.row == next))
                    && output
                        .last()
                        .map_or(has_prefix, |previous: &ProjectionPlanRow| !previous.wrapped);
                if standalone_start {
                    output.push(ProjectionPlanRow {
                        raw_slices: SmallVec::new(),
                        row_source: None,
                        wrapped: false,
                        kind: ProjectedRowKind::BlockSpacer { next },
                        archived_file: None,
                    });
                    emitted.insert(next);
                }
            }
            output.push(row);
        }
        self.rows = output;
        self.spacer_count += emitted.len();
        self.rebuild_raw_row_placements();
        self
    }

    /// Insert whole host rows only before a proven, standalone raw boundary.
    /// This transform never changes source slices, PTY dimensions, or copying.
    fn splice_native_chrome(
        mut self,
        boundaries: &[ChromeBoundary],
        spare_tail_rows: usize,
        viewport_rows: usize,
    ) -> Self {
        if boundaries.is_empty() {
            return self;
        }
        let by_row: BTreeMap<_, _> = boundaries.iter().map(|b| (b.next, *b)).collect();
        let mut output: Vec<ProjectionPlanRow> =
            Vec::with_capacity(self.rows.len() + boundaries.len());
        let mut emitted = BTreeSet::new();
        for row in self.rows {
            let source_row = row
                .row_source
                .map(|source| source.raw_row)
                .or(match row.kind {
                    ProjectedRowKind::CollapsedSummary { hidden_range, .. } => {
                        Some(hidden_range.start.row)
                    }
                    _ => None,
                });
            if let Some(boundary) = source_row.and_then(|source| by_row.get(&source)).copied() {
                let header_summary = matches!((row.kind, boundary.kind),
                    (ProjectedRowKind::CollapsedSummary { key, .. }, ChromeKind::Header { zone_id }) if key.zone_id == zone_id);
                let standalone = (row.kind == ProjectedRowKind::Raw || header_summary)
                    && !emitted.contains(&boundary.next)
                    && row.raw_slices.first().is_none_or(|slice| {
                        slice.view_col_start == 0 && slice.source.col_start == 0
                    })
                    && row.raw_slices.iter().all(|slice| {
                        slice
                            .origin
                            .is_some_and(|origin| origin.row == boundary.next)
                    })
                    && output.last().is_none_or(|previous| !previous.wrapped);
                if standalone {
                    for line in 0..boundary.rows {
                        output.push(ProjectionPlanRow {
                            raw_slices: SmallVec::new(),
                            row_source: None,
                            wrapped: false,
                            kind: ProjectedRowKind::BlockChrome { boundary, line },
                            archived_file: None,
                        });
                    }
                    self.spacer_count += boundary.rows;
                    emitted.insert(boundary.next);
                }
            }
            output.push(row);
        }
        let trim = spare_tail_rows
            .min(self.spacer_count)
            .min(output.len().saturating_sub(viewport_rows));
        output.truncate(output.len().saturating_sub(trim));
        self.rows = output;
        self.raw_slice_count = self.rows.iter().map(|row| row.raw_slices.len()).sum();
        self.rebuild_raw_row_placements();
        self
    }

    fn has_transforms(&self) -> bool {
        self.spacer_count > 0 || !self.effective_collapsed.is_empty() || !self.chat_rows.is_empty()
    }

    fn summary_row(&self, zone_id: u64) -> Option<usize> {
        self.rows.iter().position(|row| {
            matches!(
                row.kind,
                ProjectedRowKind::CollapsedSummary { key, .. } if key.zone_id == zone_id
            )
        })
    }

    fn raw_absolute_row(&self, raw_row: RawRowId) -> Option<usize> {
        self.raw_rows
            .iter()
            .find(|placement| placement.raw_row == raw_row)
            .map(|placement| placement.absolute_row)
    }

    fn raw_cell_document_row(&self, origin: RawCellOrigin) -> Option<usize> {
        self.rows.iter().position(|row| {
            row.raw_slices.iter().any(|slice| {
                slice.origin.is_some_and(|slice_origin| {
                    slice_origin.row == origin.row
                        && origin.col >= slice_origin.col_start
                        && origin.col < slice_origin.col_start.saturating_add(slice.len)
                })
            })
        })
    }

    /// Document row and column this stable endpoint occupies in *this* plan,
    /// or `None` when it can no longer be placed safely.
    ///
    /// Fails closed on purpose, and deliberately has no summary fallback: the
    /// scroll anchor may land on a collapsed block's summary row, but a
    /// selection endpoint must not. Summary and padding rows carry no raw
    /// slices, so an endpoint parked on one would either copy nothing or, with
    /// both endpoints collapsing onto the same summary, silently yield an
    /// empty clipboard.
    fn selection_point_for_anchor(
        &self,
        anchor: ProjectedSelectionAnchor,
    ) -> Option<(usize, usize)> {
        match anchor {
            ProjectedSelectionAnchor::Cell(origin) => {
                if let Some(row) = self.raw_cell_document_row(origin) {
                    // A reflowed row may start midway through a raw row, or
                    // join several raw rows. Raw columns are not view columns.
                    let slice = self.rows[row].raw_slices.iter().find(|slice| {
                        slice.origin.is_some_and(|start| {
                            start.row == origin.row
                                && origin.col >= start.col_start
                                && origin.col - start.col_start < slice.len
                        })
                    })?;
                    return Some((
                        row,
                        slice.view_col_start + origin.col - slice.origin?.col_start,
                    ));
                }
                // Hidden cells are not trailing whitespace. In particular a
                // collapsed prefix can leave just one visible suffix row.
                if self.summary_owning_raw_cell(origin).is_some() {
                    return None;
                }
                // A live grid row carries an origin for every column, blanks
                // included, but the same row in scrollback keeps slices only up
                // to its real text. Without this arm an endpoint dropped past
                // the end of a line — which is every triple-click line
                // selection — would evaporate the moment that row scrolled.
                let placement = self
                    .raw_rows
                    .iter()
                    .find(|placement| placement.raw_row == origin.row)?;
                let (first, last) = (placement.first_view_row?, placement.last_view_row?);
                if first != last {
                    // Soft-wrapped across several planned rows: which one holds
                    // a column past the text is ambiguous, so refuse.
                    return None;
                }
                self.row_is_raw(first)
                    .then(|| (first, origin.col.min(self.cols.saturating_sub(1))))
            }
            ProjectedSelectionAnchor::Row { row, col } => {
                let document_row = self.raw_row_document_row(row)?;
                self.row_is_raw(document_row)
                    .then(|| (document_row, col.min(self.cols.saturating_sub(1))))
            }
        }
    }

    /// Whole-line endpoints for a retained document row, including offscreen
    /// anchors. Direct row indexing and the first/last slices keep each drag
    /// O(1) in history size; no source cells are decoded or plan cloned here.
    fn selection_line_endpoints(
        &self,
        document_row: usize,
    ) -> Option<(ProjectedSelectionEndpoint, ProjectedSelectionEndpoint)> {
        let row = self.rows.get(document_row)?;
        if !matches!(row.kind, ProjectedRowKind::Raw) {
            return None;
        }
        if let (Some(first), Some(last)) = (row.raw_slices.first(), row.raw_slices.last()) {
            return Some((
                ProjectedSelectionEndpoint::from_raw_slice(document_row, first, 0)?,
                ProjectedSelectionEndpoint::from_raw_slice(
                    document_row,
                    last,
                    last.len.checked_sub(1)?,
                )?,
            ));
        }
        let raw_row = row.row_source?.raw_row;
        if !raw_row.is_tracked() {
            return None;
        }
        let endpoint = |col| ProjectedSelectionEndpoint {
            point: (document_row, col),
            anchor: ProjectedSelectionAnchor::Row { row: raw_row, col },
        };
        Some((endpoint(0), endpoint(self.cols.checked_sub(1)?)))
    }

    /// Whether a planned row carries real content rather than a collapsed
    /// summary or structural padding.
    fn row_is_raw(&self, document_row: usize) -> bool {
        self.rows
            .get(document_row)
            .is_some_and(|row| matches!(row.kind, ProjectedRowKind::Raw))
    }

    fn raw_row_document_row(&self, raw_row: RawRowId) -> Option<usize> {
        self.raw_rows
            .iter()
            .find(|placement| placement.raw_row == raw_row)
            .and_then(|placement| placement.first_view_row)
    }

    fn summary_owning_raw_cell(&self, origin: RawCellOrigin) -> Option<usize> {
        let absolute = self.raw_absolute_row(origin.row)?;
        let collapse = self.resolved_collapses.iter().find(|collapse| {
            if absolute < collapse.start_absolute || absolute > collapse.end_absolute {
                return false;
            }
            let after_start =
                absolute > collapse.start_absolute || origin.col >= collapse.range.start.col;
            let before_end =
                absolute < collapse.end_absolute || origin.col < collapse.range.end.col;
            after_start && before_end
        })?;
        self.summary_row(collapse.range.zone_id)
    }

    fn document_row_for_anchor(&self, anchor: ProjectedTopAnchor) -> Option<usize> {
        match anchor {
            ProjectedTopAnchor::RawCell(origin) => self
                .raw_cell_document_row(origin)
                .or_else(|| self.summary_owning_raw_cell(origin)),
            ProjectedTopAnchor::RawRow(row) => self.raw_row_document_row(row).or_else(|| {
                let absolute = self.raw_absolute_row(row)?;
                let collapse = self.resolved_collapses.iter().find(|collapse| {
                    absolute >= collapse.start_absolute && absolute <= collapse.end_absolute
                })?;
                self.summary_row(collapse.range.zone_id)
            }),
            ProjectedTopAnchor::Spacer { next } => self
                .rows
                .iter()
                .position(|row| row.kind == ProjectedRowKind::BlockSpacer { next })
                .or_else(|| self.raw_row_document_row(next)),
            ProjectedTopAnchor::Chrome { boundary, line } => self
                .rows
                .iter()
                .position(|row| row.kind == ProjectedRowKind::BlockChrome { boundary, line })
                .or_else(|| self.raw_row_document_row(boundary.next)),
            ProjectedTopAnchor::Summary {
                zone_id,
                hidden_range,
            } => self.summary_row(zone_id).or_else(|| {
                self.raw_cell_document_row(RawCellOrigin {
                    row: hidden_range.start.row,
                    col: hidden_range.start.col,
                })
                .or_else(|| self.raw_row_document_row(hidden_range.start.row))
                .or_else(|| {
                    let start = self.raw_absolute_row(hidden_range.start.row)?;
                    let end = self.raw_absolute_row(hidden_range.end.row)?;
                    self.raw_rows
                        .iter()
                        .filter(|placement| {
                            placement.absolute_row >= start && placement.absolute_row <= end
                        })
                        .find_map(|placement| placement.first_view_row)
                })
            }),
        }
    }

    #[cfg(test)]
    fn metadata_units(&self) -> usize {
        self.rows.len() + self.raw_rows.len() + self.raw_slice_count
    }
}

/// User-owned semantic transforms applied to the primary Block Mode history.
/// An empty policy is the identity and must retain the P0 projection fast path.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Stage A contract; policy storage/wiring lands in the next slice.
pub struct ProjectionPolicy {
    revision: u64,
    collapsed: BTreeSet<u64>,
    block_spacing: bool,
    retain_identity_canvas: bool,
    inline_scope_floor: Option<usize>,
    native_chrome: bool,
    organism_rows: usize,
    chat: bool,
    command_bubbles: bool,
}

impl Default for ProjectionPolicy {
    fn default() -> Self {
        Self {
            revision: 1,
            collapsed: BTreeSet::new(),
            block_spacing: false,
            retain_identity_canvas: false,
            inline_scope_floor: None,
            native_chrome: false,
            organism_rows: 0,
            chat: false,
            command_bubbles: true,
        }
    }
}

#[allow(dead_code)]
impl ProjectionPolicy {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn is_identity(&self) -> bool {
        !self.retain_identity_canvas
            && self.collapsed.is_empty()
            && !self.block_spacing
            && !self.native_chrome
            && !self.chat
    }

    fn scoped_identity(floor: usize) -> Self {
        Self {
            retain_identity_canvas: true,
            inline_scope_floor: Some(floor),
            ..Self::default()
        }
    }

    /// Spacing is a display transform, never a PTY resize or a raw blank line.
    pub fn set_chat(&mut self, enabled: bool) -> bool {
        if self.chat == enabled {
            return false;
        }
        let Some(revision) = self.revision.checked_add(1) else {
            return false;
        };
        self.chat = enabled;
        self.revision = revision;
        true
    }

    pub fn is_chat(&self) -> bool {
        self.chat
    }

    /// Prompt docking is shared; right-aligned command bubbles belong to Chat.
    pub fn set_command_bubbles(&mut self, enabled: bool) -> bool {
        if self.command_bubbles == enabled {
            return false;
        }
        let Some(revision) = self.revision.checked_add(1) else {
            return false;
        };
        self.command_bubbles = enabled;
        self.revision = revision;
        true
    }

    pub fn set_block_spacing(&mut self, enabled: bool) -> bool {
        if self.block_spacing == enabled {
            return false;
        }
        let Some(revision) = self.revision.checked_add(1) else {
            return false;
        };
        self.block_spacing = enabled;
        self.revision = revision;
        true
    }

    /// Shell uses ordinary rows. Unified retains command origins without
    /// card chrome. Block and Chat dock the prompt and differ in bubble layout.
    pub fn set_presentation(&mut self, mode: crate::config::TerminalMode) -> bool {
        use crate::config::TerminalMode;
        let mut changed = self.set_chat(mode.docked());
        changed |= self.set_command_bubbles(mode == TerminalMode::Chat);
        changed |= self.set_native_chrome(mode.docked(), 0);
        changed |= self.set_retain_identity_canvas(mode == TerminalMode::Unified);
        changed
    }

    fn set_retain_identity_canvas(&mut self, enabled: bool) -> bool {
        if self.retain_identity_canvas == enabled {
            return false;
        }
        let Some(revision) = self.revision.checked_add(1) else {
            return false;
        };
        self.retain_identity_canvas = enabled;
        self.revision = revision;
        true
    }

    pub fn set_native_chrome(&mut self, enabled: bool, organism_rows: usize) -> bool {
        let rows = organism_rows.min(8);
        if self.native_chrome == enabled && self.organism_rows == rows {
            return false;
        }
        let Some(revision) = self.revision.checked_add(1) else {
            return false;
        };
        self.native_chrome = enabled;
        self.organism_rows = rows;
        self.revision = revision;
        true
    }

    pub fn is_collapsed(&self, zone_id: u64) -> bool {
        self.collapsed.contains(&zone_id)
    }

    pub fn collapsed_zone_ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.collapsed.iter().copied()
    }

    fn ids(&self) -> SmallVec<[u64; 4]> {
        self.collapsed.iter().copied().collect()
    }

    pub fn collapse(&mut self, zone_id: u64) -> bool {
        if self.collapsed.contains(&zone_id) {
            return false;
        }
        let Some(next_revision) = self.revision.checked_add(1) else {
            return false;
        };
        self.collapsed.insert(zone_id);
        self.revision = next_revision;
        true
    }

    pub fn expand(&mut self, zone_id: u64) -> bool {
        if !self.collapsed.contains(&zone_id) {
            return false;
        }
        let Some(next_revision) = self.revision.checked_add(1) else {
            return false;
        };
        self.collapsed.remove(&zone_id);
        self.revision = next_revision;
        true
    }
}

/// Complete immutable identity of a projected viewport materialization.
/// Consumer caches use this key instead of the diagnostic view revision.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProjectionKey {
    pub source: ProjectionSourceRevision,
    pub scroll_offset: usize,
    pub rows: usize,
    pub cols: usize,
    pub mode: ProjectionMode,
    pub policy_revision: u64,
    pub policy_ids: std::sync::Arc<[u64]>,
    pub block_spacing: bool,
    pub plan_revision: u64,
    pub document_rows: usize,
}

/// Immutable view of the existing terminal materialization plus stable raw
/// provenance. P0 is deliberately identity-only: it cannot collapse, filter,
/// delete, or otherwise change visible cells.
#[derive(Clone)]
#[allow(dead_code)] // Transformed fields are consumed by the P1 UI wiring slice.
pub struct ProjectedViewport {
    unavailable: Option<ProjectionUnavailable>,
    native_clusters: std::sync::Arc<BTreeMap<(usize, usize), std::sync::Arc<str>>>,
    cells: std::sync::Arc<VisibleRows>,
    row_wrapped: std::sync::Arc<Vec<bool>>,
    row_kinds: std::sync::Arc<Vec<ProjectedRowKind>>,
    provenance: std::sync::Arc<ProjectedProvenance>,
    raw_span_index: std::sync::Arc<Vec<usize>>,
    /// Sorted `(raw row, display row)` pairs. A display row may contain cells
    /// from more than one soft-wrapped raw row, while a logically empty raw
    /// row contributes only row provenance and no cell-origin span.
    raw_row_index: std::sync::Arc<Vec<(RawRowId, usize)>>,
    source_revision: ProjectionSourceRevision,
    view_revision: u64,
    identity_fast_path: bool,
    mode: ProjectionMode,
    scroll_offset: usize,
    policy_revision: u64,
    policy_ids: std::sync::Arc<[u64]>,
    block_spacing: bool,
    document_rows: usize,
    document_start: usize,
    top_padding: usize,
    effective_collapsed: std::sync::Arc<BTreeSet<u64>>,
    plan_revision: u64,
    chat_rows: std::sync::Arc<Vec<crate::chat_mode::ChatRow>>,
    document_row_map: std::sync::Arc<Vec<Option<usize>>>,
    /// One retained row above the logical viewport for fractional canvas motion.
    /// Its provenance is real, but it does not increase the viewport capacity.
    canvas_head: bool,
}

// Preserve the established diagnostic representation for valid snapshots.
// The new failure state is additive and must remain visible when present;
// no existing field or immutable replay evidence is normalized away.
impl std::fmt::Debug for ProjectedViewport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("ProjectedViewport");
        if self.unavailable.is_some() {
            debug.field("unavailable", &self.unavailable);
        }
        debug.field("cells", &self.cells);
        debug.field("row_wrapped", &self.row_wrapped);
        debug.field("row_kinds", &self.row_kinds);
        debug.field("provenance", &self.provenance);
        debug.field("raw_span_index", &self.raw_span_index);
        debug.field("raw_row_index", &self.raw_row_index);
        debug.field("source_revision", &self.source_revision);
        debug.field("view_revision", &self.view_revision);
        debug.field("identity_fast_path", &self.identity_fast_path);
        debug.field("mode", &self.mode);
        debug.field("scroll_offset", &self.scroll_offset);
        debug.field("policy_revision", &self.policy_revision);
        debug.field("policy_ids", &self.policy_ids);
        debug.field("block_spacing", &self.block_spacing);
        debug.field("document_rows", &self.document_rows);
        debug.field("document_start", &self.document_start);
        debug.field("top_padding", &self.top_padding);
        debug.field("effective_collapsed", &self.effective_collapsed);
        debug.field("plan_revision", &self.plan_revision);
        debug.field("chat_rows", &self.chat_rows);
        debug.field("document_row_map", &self.document_row_map);
        debug.field("canvas_head", &self.canvas_head);
        debug.finish()
    }
}

#[cfg(test)]
#[path = "terminal/canvas_tests.rs"]
mod canvas_tests;

#[allow(dead_code)] // Transformed accessors are consumed by the P1 UI wiring slice.
impl ProjectedViewport {
    pub fn unavailable(&self) -> Option<ProjectionUnavailable> {
        self.unavailable
    }
    pub fn chat_rows(&self) -> &[crate::chat_mode::ChatRow] {
        &self.chat_rows
    }

    pub fn cells(&self) -> &[Vec<TerminalCell>] {
        self.cells.as_ref()
    }

    /// Borrow immutable engine rows without the legacy nested-Vec conversion.
    pub fn row_view(&self) -> RowView<'_> {
        self.cells.view()
    }

    pub(crate) fn has_native_clusters(&self) -> bool {
        !self.native_clusters.is_empty()
    }

    /// Original UTF-8 frozen with these exact published scalar rows.
    pub(crate) fn native_cluster_text(&self, row: usize, column: usize) -> Option<&str> {
        self.native_clusters.get(&(row, column)).map(AsRef::as_ref)
    }

    pub fn row_wrapped(&self) -> &[bool] {
        self.row_wrapped.as_ref()
    }

    pub fn wrap_margins(&self) -> &[WrapMargin] {
        self.cells.wrap_margins()
    }

    pub fn blocked_file_rows(&self) -> &[bool] {
        self.cells.blocked_file_rows()
    }

    pub fn row_kinds(&self) -> &[ProjectedRowKind] {
        self.row_kinds.as_ref()
    }

    pub fn view_to_raw(&self, cell: ViewportCell) -> Option<RawCellOrigin> {
        let start = self
            .provenance
            .origin_spans
            .partition_point(|span| span.view_row < cell.row);
        self.provenance.origin_spans[start..]
            .iter()
            .take_while(|span| span.view_row == cell.row)
            .find_map(|span| span.view_to_raw(cell))
    }

    pub fn raw_to_view(&self, origin: RawCellOrigin) -> Option<ViewportCell> {
        if !origin.row.is_tracked() {
            return None;
        }
        let start = self
            .raw_span_index
            .partition_point(|index| self.provenance.origin_spans[*index].raw_row < origin.row);
        self.raw_span_index[start..]
            .iter()
            .map(|index| &self.provenance.origin_spans[*index])
            .take_while(|span| span.raw_row == origin.row)
            .find_map(|span| span.raw_to_view(origin))
    }

    /// Map a non-empty half-open raw range only when one affine origin span
    /// covers it in full. This is an O(log spans) all-or-nothing query for
    /// consumers such as Kitty placements; it never bridges a collapsed gap.
    pub fn raw_range_to_view(&self, start: RawCellOrigin, len: usize) -> Option<ViewportCell> {
        if len == 0 || !start.row.is_tracked() {
            return None;
        }
        let raw_end = start.col.checked_add(len)?;
        let insertion = self.raw_span_index.partition_point(|index| {
            let span = self.provenance.origin_spans[*index];
            (span.raw_row, span.raw_col_start) <= (start.row, start.col)
        });
        let span = insertion
            .checked_sub(1)
            .and_then(|position| self.raw_span_index.get(position))
            .map(|index| self.provenance.origin_spans[*index])?;
        let span_len = span.view_col_end.checked_sub(span.view_col_start)?;
        let span_raw_end = span.raw_col_start.checked_add(span_len)?;
        if span.raw_row != start.row || start.col < span.raw_col_start || raw_end > span_raw_end {
            return None;
        }
        Some(ViewportCell {
            row: span.view_row,
            col: span.view_col_start + start.col - span.raw_col_start,
        })
    }

    /// Inclusive display-row bounds occupied by one tracked raw row.
    pub fn raw_row_view_bounds(&self, row: RawRowId) -> Option<(usize, usize)> {
        if !row.is_tracked() {
            return None;
        }
        let start = self
            .raw_row_index
            .partition_point(|(raw_row, _)| *raw_row < row);
        let mut rows = self.raw_row_index[start..]
            .iter()
            .take_while(|(raw_row, _)| *raw_row == row)
            .map(|(_, view_row)| *view_row);
        let first = rows.next()?;
        Some(rows.fold((first, first), |(min, max), view_row| {
            (min.min(view_row), max.max(view_row))
        }))
    }

    /// Snapshot-local absolute buffer row backing the first real cell on a
    /// display row. Structural padding has no answer and fails closed.
    pub fn view_row_absolute(&self, view_row: usize) -> Option<usize> {
        self.provenance
            .row_sources
            .get(view_row)
            .copied()
            .flatten()
            .map(|source| source.raw_absolute_row)
    }

    /// Absolute source rows with visible cells, including secondary origins
    /// on a reflowed display row. A source row may appear more than once.
    pub(crate) fn visible_origin_rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.provenance
            .origin_spans
            .iter()
            .map(|span| span.raw_absolute_row)
    }

    pub fn key(&self) -> ProjectionKey {
        ProjectionKey {
            source: self.source_revision,
            scroll_offset: self.scroll_offset,
            rows: self.cells.len(),
            cols: self.cells.first().map_or(0, <[_]>::len),
            mode: self.mode,
            policy_revision: self.policy_revision,
            policy_ids: std::sync::Arc::clone(&self.policy_ids),
            block_spacing: self.block_spacing,
            plan_revision: self.plan_revision,
            document_rows: self.document_rows,
        }
    }

    pub fn view_revision(&self) -> u64 {
        self.view_revision
    }

    /// P0 projections are semantic identities even when the terminal's legacy
    /// history materializer itself has to reflow retained rows for display.
    pub fn is_identity(&self) -> bool {
        self.mode != ProjectionMode::Transformed
    }

    /// Whether provenance was built by the direct live-grid O(rows * cols)
    /// path, with no legacy history reflow required.
    pub fn uses_identity_fast_path(&self) -> bool {
        self.identity_fast_path
    }

    pub fn mode(&self) -> ProjectionMode {
        self.mode
    }

    pub fn scroll_offset(&self) -> usize {
        self.scroll_offset
    }

    pub fn policy_revision(&self) -> u64 {
        self.policy_revision
    }

    pub fn document_rows(&self) -> usize {
        self.document_rows
    }

    pub fn document_start(&self) -> usize {
        self.document_start
    }

    pub fn top_padding(&self) -> usize {
        self.top_padding
    }

    pub fn view_document_row(&self, view_row: usize) -> Option<usize> {
        if !self.document_row_map.is_empty() {
            return self.document_row_map.get(view_row).copied().flatten();
        }
        (view_row >= self.top_padding && view_row < self.cells.len()).then(|| {
            self.document_start
                .saturating_add(view_row - self.top_padding)
        })
    }

    pub fn max_scroll_offset(&self) -> usize {
        self.document_rows.saturating_sub(
            self.cells
                .len()
                .saturating_sub(usize::from(self.canvas_head)),
        )
    }

    pub fn has_canvas_head(&self) -> bool {
        self.canvas_head
    }

    pub fn effective_collapsed(&self) -> &BTreeSet<u64> {
        self.effective_collapsed.as_ref()
    }

    #[cfg(test)]
    fn origin_span_count(&self) -> usize {
        self.provenance.origin_spans.len()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProjectedViewportCacheKey {
    canvas_head: bool,
    cursor: jterm_engine::frame::Cursor,
    grid_version: u64,
    history_revision: u64,
    row_identity_revision: u64,
    scroll_offset: usize,
    rows: usize,
    cols: usize,
    use_alt_buffer: bool,
    mode: ProjectionMode,
    policy_revision: u64,
    policy_ids: SmallVec<[u64; 4]>,
    block_spacing: bool,
    retain_identity_canvas: bool,
    inline_scope_floor: Option<usize>,
    spacing_boundaries: SmallVec<[RawRowId; 4]>,
    chrome_boundaries: SmallVec<[ChromeBoundary; 4]>,
    chrome_tail_rows: usize,
    view_scroll_offset: usize,
    chat: Option<chat_projection::ChatPlanKey>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProjectionPlanCacheKey {
    history_revision: u64,
    history_len: usize,
    scrollback_pushes: u64,
    full_screen_scroll_revision: u64,
    grid_row_ids: SmallVec<[RawRowId; 64]>,
    row_identity_revision: u64,
    rows: usize,
    cols: usize,
    row_wrapped: SmallVec<[bool; 64]>,
    policy_revision: u64,
    policy_ids: SmallVec<[u64; 4]>,
    block_spacing: bool,
    retain_identity_canvas: bool,
    inline_scope_floor: Option<usize>,
    spacing_boundaries: SmallVec<[RawRowId; 4]>,
    chrome_boundaries: SmallVec<[ChromeBoundary; 4]>,
    chrome_tail_rows: usize,
    next_zone_id: u64,
    zone_count: usize,
    provenance_count: usize,
    chat: Option<chat_projection::ChatPlanKey>,
}

type ProjectionPlanCache = (ProjectionPlanCacheKey, std::sync::Arc<ProjectionPlan>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProjectedTopAnchor {
    RawCell(RawCellOrigin),
    RawRow(RawRowId),
    Spacer {
        next: RawRowId,
    },
    Chrome {
        boundary: ChromeBoundary,
        line: usize,
    },
    Summary {
        zone_id: u64,
        hidden_range: FinishedOutputRange,
    },
}

/// Session-owned scroll state for a transformed block document. Alternate
/// screen and Block-off bypass park this state instead of rewriting it.
#[derive(Clone, Debug)]
#[allow(dead_code)] // Session wiring lands in the next slice.
pub struct ProjectionViewState {
    reading_hold: bool,
    held_history_revision: u64,
    offset_from_bottom: usize,
    follow_bottom: bool,
    top_anchor: Option<ProjectedTopAnchor>,
    last_plan_key: Option<ProjectionPlanCacheKey>,
    last_viewport_rows: Option<usize>,
}

impl Default for ProjectionViewState {
    fn default() -> Self {
        Self {
            reading_hold: false,
            held_history_revision: 0,
            offset_from_bottom: 0,
            follow_bottom: true,
            top_anchor: None,
            last_plan_key: None,
            last_viewport_rows: None,
        }
    }
}

#[allow(dead_code)] // Session wiring lands in the next slice.
impl ProjectionViewState {
    pub fn invalidate_unavailable(&mut self) {
        self.last_plan_key = None;
        self.top_anchor = None;
        // Retain only the numeric request, never its former raw-row anchor.
        // Otherwise an idle redraw could silently retry at the cheap bottom.
        self.reading_hold = false;
        self.follow_bottom = self.offset_from_bottom == 0;
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Pin even an offset-zero viewport while a completed block is being read.
    /// Raw/synthetic anchors are the same ones used for folded scrollback.
    pub fn hold_reading_position(&mut self, viewport: &ProjectedViewport) {
        if !self.reading_hold {
            self.top_anchor = TerminalState::projected_top_anchor(viewport);
            self.reading_hold = true;
            self.held_history_revision = viewport.source_revision.history;
            self.follow_bottom = false;
        }
    }

    pub fn release_reading_position(&mut self) {
        self.reading_hold = false;
    }

    pub fn offset_from_bottom(&self) -> usize {
        self.offset_from_bottom
    }

    pub fn set_offset(&mut self, offset: usize, viewport: &ProjectedViewport) {
        self.offset_from_bottom = offset.min(viewport.max_scroll_offset());
        self.follow_bottom = self.offset_from_bottom == 0;
    }

    pub fn scroll(&mut self, lines: isize, viewport: &ProjectedViewport) {
        let offset = if lines > 0 {
            self.offset_from_bottom.saturating_add(lines as usize)
        } else {
            self.offset_from_bottom.saturating_sub(lines.unsigned_abs())
        };
        self.set_offset(offset, viewport);
    }

    pub fn scroll_to_bottom(&mut self) {
        self.reading_hold = false;
        self.offset_from_bottom = 0;
        self.follow_bottom = true;
        self.top_anchor = None;
    }
}

type ProjectedViewportCache = (ProjectedViewportCacheKey, std::sync::Arc<ProjectedViewport>);

#[derive(Debug)]
struct ProjectedLine {
    cells: Vec<TerminalCell>,
    spans: Vec<LineOriginSpan>,
    row_source: Option<RowSource>,
    continues: bool,
    wrapped: bool,
    wrap_margin: WrapMargin,
    file_links_blocked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RowSource {
    raw_row: RawRowId,
    raw_absolute_row: usize,
}

#[derive(Debug)]
struct ProjectedProvenance {
    origin_spans: Vec<OriginSpan>,
    row_sources: Vec<Option<RowSource>>,
}

struct MaterializedProjection {
    cells: Vec<Vec<TerminalCell>>,
    row_wrapped: Vec<bool>,
    wrap_margins: Vec<WrapMargin>,
    blocked_file_rows: Vec<bool>,
    row_kinds: Vec<ProjectedRowKind>,
    provenance: ProjectedProvenance,
    scroll_offset: usize,
    document_start: usize,
    top_padding: usize,
    chat_rows: Vec<crate::chat_mode::ChatRow>,
    document_row_map: Vec<Option<usize>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LineOriginSpan {
    view_col_start: usize,
    view_col_end: usize,
    raw_row: RawRowId,
    raw_col_start: usize,
    raw_absolute_row: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct OriginSpan {
    view_row: usize,
    view_col_start: usize,
    view_col_end: usize,
    raw_row: RawRowId,
    raw_col_start: usize,
    // Dense source position at publication. The stable ID below must still
    // match before this private lookup hint may read an annotation.
    raw_absolute_row: usize,
}

// Keep the established scalar replay/debug representation unchanged. The
// lookup hint is not a new external identity or coordinate contract.
impl std::fmt::Debug for OriginSpan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OriginSpan")
            .field("view_row", &self.view_row)
            .field("view_col_start", &self.view_col_start)
            .field("view_col_end", &self.view_col_end)
            .field("raw_row", &self.raw_row)
            .field("raw_col_start", &self.raw_col_start)
            .finish()
    }
}

impl OriginSpan {
    fn view_to_raw(&self, cell: ViewportCell) -> Option<RawCellOrigin> {
        (cell.row == self.view_row
            && (self.view_col_start..self.view_col_end).contains(&cell.col)
            && self.raw_row.is_tracked())
        .then(|| RawCellOrigin {
            row: self.raw_row,
            col: self.raw_col_start + cell.col - self.view_col_start,
        })
    }

    fn raw_to_view(&self, origin: RawCellOrigin) -> Option<ViewportCell> {
        let len = self.view_col_end - self.view_col_start;
        (origin.row == self.raw_row
            && (self.raw_col_start..self.raw_col_start + len).contains(&origin.col))
        .then(|| ViewportCell {
            row: self.view_row,
            col: self.view_col_start + origin.col - self.raw_col_start,
        })
    }
}

fn projected_copy_cell_flags(
    planned: &ProjectionPlanRow,
    column: usize,
    scrollback: &VecDeque<ScrollbackLine>,
    grid: &TerminalGrid,
    history_cache: &mut Option<(usize, Vec<TerminalCell>)>,
) -> Option<StyleFlags> {
    let slice = planned.raw_slices.iter().find(|slice| {
        column >= slice.view_col_start && column < slice.view_col_start.saturating_add(slice.len)
    })?;
    let source_column = slice
        .source
        .col_start
        .checked_add(column.checked_sub(slice.view_col_start)?)?;
    let absolute = slice.source.absolute_row;
    if absolute < scrollback.len() {
        if history_cache.as_ref().map(|(row, _)| *row) != Some(absolute) {
            *history_cache = Some((absolute, decompress_history_row(scrollback.get(absolute)?)));
        }
        history_cache
            .as_ref()?
            .1
            .get(source_column)
            .map(|cell| cell.flags)
    } else {
        let row = absolute.checked_sub(scrollback.len())?;
        (row < grid.rows())
            .then(|| grid[row].get(source_column).map(|cell| cell.flags))
            .flatten()
    }
}

/// Pure projection-to-text core. The caller validates the selection/cache revision
/// before entering; host chrome and collapsed cells never become selected text.
#[cfg(feature = "native-grapheme-stable")]
fn certified_emoji_joiners(cluster: &str) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    let count = cluster.chars().filter(|c| *c == '\u{200d}').count();
    if count == 0
        || cluster.len() > 64
        || cluster.starts_with('\u{200d}')
        || cluster.ends_with('\u{200d}')
        || cluster.graphemes(true).count() != 1
        || cluster.width() != 2
    {
        return 0;
    }
    let without: String = cluster.chars().filter(|c| *c != '\u{200d}').collect();
    // unicode-width's emoji ZWJ contraction, together with a complete UAX29
    // grapheme, is required. Merely containing a joiner or being two cells is
    // insufficient. Other controls/invisibles retain the exact old policy.
    if without.width() <= 2 || crate::block_mode::clipboard_multiline_is_unsafe(&without) {
        return 0;
    }
    count
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct SelectedClipboardControls {
    joiners: usize,
    presentation_selectors: usize,
    text_selectors: usize,
    wrap_keycap_selectors: usize,
}

#[cfg(feature = "native-grapheme-stable")]
fn certified_emoji_presentation(cluster: &str) -> bool {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

    let mut scalars = cluster.chars();
    let (Some(base), Some('\u{fe0f}'), None) = (scalars.next(), scalars.next(), scalars.next())
    else {
        return false;
    };
    // The in-row growth model admitted one narrow base and its emoji
    // presentation selector as one two-column grapheme.
    let mut encoded = [0; 4];
    base.width() == Some(1)
        && cluster.width() == 2
        && cluster.graphemes(true).count() == 1
        && !crate::block_mode::clipboard_multiline_is_unsafe(base.encode_utf8(&mut encoded))
}

#[cfg(feature = "native-grapheme-stable")]
fn certified_text_presentation(cluster: &str) -> bool {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    let mut scalars = cluster.chars();
    let (Some(base), Some('\u{fe0e}'), None) = (scalars.next(), scalars.next(), scalars.next())
    else {
        return false;
    };
    let mut bytes = [0; 4];
    base.width() == Some(2)
        && cluster.width() == 1
        && cluster.graphemes(true).count() == 1
        && !crate::block_mode::clipboard_multiline_is_unsafe(base.encode_utf8(&mut bytes))
}

/// A wrap keycap gets credit only for a certified complete ASCII-key cluster.
#[cfg(feature = "native-grapheme-stable")]
fn certified_wrap_keycap_selector(cluster: &str) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    let mut chars = cluster.chars();
    let (Some(base), Some('\u{fe0f}'), Some('\u{20e3}'), None) =
        (chars.next(), chars.next(), chars.next(), chars.next())
    else {
        return 0;
    };
    usize::from(
        matches!(base, '0'..='9' | '#' | '*')
            && cluster.width() == 2
            && cluster.graphemes(true).count() == 1
            && !crate::block_mode::clipboard_multiline_is_unsafe(&format!("{base}\u{20e3}")),
    )
}

fn record_selected_cluster(
    cluster: &str,
    ledger: Option<&std::cell::Cell<SelectedClipboardControls>>,
) {
    #[cfg(feature = "native-grapheme-stable")]
    if let Some(ledger) = ledger {
        let mut controls = ledger.get();
        controls.joiners = controls
            .joiners
            .saturating_add(certified_emoji_joiners(cluster));
        controls.presentation_selectors = controls
            .presentation_selectors
            .saturating_add(usize::from(certified_emoji_presentation(cluster)));
        controls.text_selectors = controls
            .text_selectors
            .saturating_add(usize::from(certified_text_presentation(cluster)));
        controls.wrap_keycap_selectors = controls
            .wrap_keycap_selectors
            .saturating_add(certified_wrap_keycap_selector(cluster));
        ledger.set(controls);
    }
    #[cfg(not(feature = "native-grapheme-stable"))]
    let _ = (cluster, ledger);
}

fn counted_native_copy_cluster<'a>(
    history: &'a VecDeque<ScrollbackLine>,
    grid: &'a TerminalGrid,
    absolute: usize,
    column: usize,
    ledger: Option<&std::cell::Cell<SelectedClipboardControls>>,
) -> Option<&'a str> {
    let cluster = native_copy_cluster(history, grid, absolute, column)?;
    record_selected_cluster(cluster, ledger);
    Some(cluster)
}

fn native_copy_cluster<'a>(
    history: &'a VecDeque<ScrollbackLine>,
    grid: &'a TerminalGrid,
    absolute: usize,
    column: usize,
) -> Option<&'a str> {
    if absolute < history.len() {
        NativeRichRow::retained_cluster(&history[absolute], column)
    } else {
        NativeRichRow::live_cluster(grid, absolute.checked_sub(history.len())?, column)
    }
}

/// Exact physical source proof only: never infer a gap from a blank cell.
fn native_synthetic_wrap_gap(
    history: &VecDeque<ScrollbackLine>,
    grid: &TerminalGrid,
    absolute: usize,
) -> Option<usize> {
    if absolute < history.len() {
        history[absolute].synthetic_margin_gap()
    } else {
        let row = absolute.checked_sub(history.len())?;
        (row < grid.rows() && grid.wrap_margin(row) == WrapMargin::SyntheticGap)
            .then(|| grid.cols().checked_sub(1))
            .flatten()
    }
}

#[cfg(test)]
fn copy_projected_cells(
    plan: &ProjectionPlan,
    selection: &ProjectedSelection,
    scrollback: &VecDeque<ScrollbackLine>,
    grid: &TerminalGrid,
) -> Option<String> {
    copy_projected_cells_with_clusters(plan, selection, scrollback, grid, false, false, None)
}

fn copy_projected_cells_with_clusters(
    plan: &ProjectionPlan,
    selection: &ProjectedSelection,
    scrollback: &VecDeque<ScrollbackLine>,
    grid: &TerminalGrid,
    rich: bool,
    drop_synthetic_seam: bool,
    ledger: Option<&std::cell::Cell<SelectedClipboardControls>>,
) -> Option<String> {
    let (start, end) = if selection.anchor.point <= selection.active.point {
        (selection.anchor.point, selection.active.point)
    } else {
        (selection.active.point, selection.anchor.point)
    };
    if start.0 >= plan.rows.len() || end.0 >= plan.rows.len() {
        return None;
    }

    let mut result = String::new();
    let mut history_cache: Option<(usize, Vec<TerminalCell>)> = None;
    let mut hard_break_pending = false;
    for document_row in start.0..=end.0 {
        let planned = &plan.rows[document_row];
        let (selected_left, selected_right) = if selection.mode == SelectionMode::Block {
            (
                selection.anchor.point.1.min(selection.active.point.1),
                selection.anchor.point.1.max(selection.active.point.1),
            )
        } else {
            (
                if document_row == start.0 { start.1 } else { 0 },
                if document_row == end.0 {
                    end.1
                } else {
                    plan.cols.saturating_sub(1)
                },
            )
        };

        if matches!(
            planned.kind,
            ProjectedRowKind::BlockSpacer { .. } | ProjectedRowKind::BlockChrome { .. }
        ) {
            continue;
        }
        if matches!(planned.kind, ProjectedRowKind::CollapsedSummary { .. }) {
            hard_break_pending = !result.ends_with('\n');
            continue;
        }
        if matches!(planned.kind, ProjectedRowKind::Raw) {
            let (selected_left, selected_right) = if selection.mode == SelectionMode::Block {
                wide_atomic_selection_columns(selected_left, selected_right, |column| {
                    projected_copy_cell_flags(planned, column, scrollback, grid, &mut history_cache)
                })?
            } else {
                (selected_left, selected_right)
            };
            if hard_break_pending {
                result.push('\n');
                hard_break_pending = false;
            }
            if planned.raw_slices.is_empty()
                && planned.row_source.is_some()
                && selected_left <= selected_right
            {
                result.extend(std::iter::repeat_n(
                    ' ',
                    selected_right
                        .min(plan.cols.saturating_sub(1))
                        .saturating_sub(selected_left)
                        .saturating_add(1),
                ));
            }
            for slice in &planned.raw_slices {
                let slice_start = slice.view_col_start;
                let slice_end = slice_start.saturating_add(slice.len);
                let overlap_start = slice_start.max(selected_left);
                let overlap_end = slice_end.min(selected_right.saturating_add(1));
                if overlap_start >= overlap_end {
                    continue;
                }
                let source = if slice.source.absolute_row < scrollback.len() {
                    if history_cache.as_ref().map(|(row, _)| *row)
                        != Some(slice.source.absolute_row)
                    {
                        history_cache = Some((
                            slice.source.absolute_row,
                            decompress_history_row(&scrollback[slice.source.absolute_row]),
                        ));
                    }
                    history_cache.as_ref()?.1.as_slice()
                } else {
                    let grid_row = slice.source.absolute_row.checked_sub(scrollback.len())?;
                    if grid_row >= grid.rows() {
                        return None;
                    }
                    &grid[grid_row]
                };
                let source_start = slice
                    .source
                    .col_start
                    .saturating_add(overlap_start - slice_start);
                let source_end = source_start.saturating_add(overlap_end - overlap_start);
                let gap = (drop_synthetic_seam
                    && selection.mode == SelectionMode::Normal
                    && document_row < end.0
                    && planned.wrapped)
                    .then(|| native_synthetic_wrap_gap(scrollback, grid, slice.source.absolute_row))
                    .flatten();
                for (offset, cell) in source.get(source_start..source_end)?.iter().enumerate() {
                    if gap == Some(source_start + offset) {
                        continue;
                    }
                    if !cell.flags.wide_continuation() {
                        if let Some(text) = rich
                            .then(|| {
                                counted_native_copy_cluster(
                                    scrollback,
                                    grid,
                                    slice.source.absolute_row,
                                    source_start + offset,
                                    ledger,
                                )
                            })
                            .flatten()
                        {
                            result.push_str(text);
                        } else {
                            result.push(cell.character);
                        }
                    }
                }
            }
            if document_row < end.0 && (selection.mode == SelectionMode::Block || !planned.wrapped)
            {
                result.push('\n');
                hard_break_pending = false;
            }
        }
    }
    Some(result)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionMode {
    Normal,
    Block,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: (usize, usize),
    pub active: (usize, usize),
    pub mode: SelectionMode,
}

struct InlineTextSelection {
    viewport: ProjectedViewport,
    range: Selection,
    dragging: bool,
}

impl InlineTextSelection {
    fn point(viewport: &ProjectedViewport, (row, col): (usize, usize)) -> Option<(usize, usize)> {
        let (left, right) = Self::row_bounds(viewport, row)?;
        let col = col.clamp(left, right);
        let cell = viewport.row_view().get(row)?.get(col)?;
        Some((
            row,
            col - usize::from(col > left && cell.flags.wide_continuation()),
        ))
    }

    fn row_bounds(viewport: &ProjectedViewport, row: usize) -> Option<(usize, usize)> {
        if !matches!(viewport.row_kinds().get(row), Some(ProjectedRowKind::Raw)) {
            return None;
        }
        TerminalState::projected_row_real_column_bounds(viewport, row)
    }

    fn columns(&self, row: usize) -> Option<(usize, usize)> {
        let Selection {
            anchor,
            active,
            mode,
        } = self.range;
        let (start, end) = (anchor.min(active), anchor.max(active));
        if !(start.0..=end.0).contains(&row) {
            return None;
        }
        let (left, right) = Self::row_bounds(&self.viewport, row)?;
        let (start_col, end_col) = match mode {
            SelectionMode::Block => (anchor.1.min(active.1), anchor.1.max(active.1)),
            SelectionMode::Normal => (
                if row == start.0 { start.1 } else { left },
                if row == end.0 { end.1 } else { right },
            ),
        };
        let cells = self.viewport.row_view().get(row)?;
        let (mut start_col, mut end_col) = (left.max(start_col), right.min(end_col));
        if start_col > end_col {
            return None;
        }
        if start_col > left && cells.get(start_col)?.flags.wide_continuation() {
            start_col -= 1;
        }
        if end_col < right && cells.get(end_col)?.flags.wide() {
            end_col += 1;
        }
        Some((start_col, end_col))
    }

    #[cfg(test)]
    fn copy(&self) -> Option<String> {
        self.copy_counted(None, false)
    }

    fn copy_counted(
        &self,
        ledger: Option<&std::cell::Cell<SelectedClipboardControls>>,
        drop_synthetic_seam: bool,
    ) -> Option<String> {
        if self.range.anchor == self.range.active {
            return None;
        }
        let (start, end) = (
            self.range.anchor.min(self.range.active),
            self.range.anchor.max(self.range.active),
        );
        let mut text = String::new();
        let mut previous_row = None;
        for row in start.0..=end.0 {
            let Some((left, right)) = self.columns(row) else {
                continue;
            };
            if let Some(previous) = previous_row {
                let soft_wrap = row == previous + 1
                    && self.range.mode == SelectionMode::Normal
                    && self.viewport.row_wrapped().get(previous) == Some(&true);
                if !soft_wrap {
                    text.push('\n');
                }
            }
            let cells = self.viewport.row_view().get(row)?;
            let skip_gap = drop_synthetic_seam
                && self.range.mode == SelectionMode::Normal
                && row < end.0
                && self.viewport.row_wrapped().get(row) == Some(&true)
                && self.viewport.wrap_margins().get(row) == Some(&WrapMargin::SyntheticGap);
            for (offset, cell) in cells.get(left..=right)?.iter().enumerate() {
                if skip_gap && left + offset + 1 == cells.len() {
                    continue;
                }
                if !cell.flags.wide_continuation() {
                    if let Some(cluster) = self.viewport.native_clusters.get(&(row, left + offset))
                    {
                        record_selected_cluster(cluster, ledger);
                        text.push_str(cluster);
                    } else {
                        text.push(cell.character);
                    }
                }
            }
            previous_row = Some(row);
        }
        Some(text)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProjectedSelection {
    plan_revision: u64,
    /// Projected width the endpoints were minted at. A rebuild at a different
    /// width rewraps every history group, so the rows *between* the endpoints
    /// change shape even when both endpoints still resolve — re-anchoring
    /// across a resize would silently select different characters.
    plan_cols: usize,
    /// Identity of the effectively-hidden set at mint time.
    ///
    /// This deliberately tracks the *effective* collapses rather than the
    /// requested policy: a collapse can stop being effective with the policy
    /// untouched (its recorded row range stops verifying), which would un-hide
    /// rows between the endpoints and silently extend the highlight over text
    /// the user never dragged across.
    hidden: std::sync::Arc<BTreeSet<u64>>,
    anchor: ProjectedSelectionEndpoint,
    active: ProjectedSelectionEndpoint,
    mode: SelectionMode,
}

/// Stable identity of one projected selection endpoint.
///
/// Document rows are plan-relative and every rebuild renumbers them: once
/// scrollback is at its cap, a single appended line trims the head and shifts
/// every document row by one. An endpoint therefore remembers the retained raw
/// cell it was placed on and is resolved again against each incoming plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProjectedSelectionAnchor {
    /// The endpoint sits on a retained raw cell.
    Cell(RawCellOrigin),
    /// The endpoint names a retained physical row but no retained cell — a
    /// logically blank row, or a column past the row's real text. `col` is a
    /// projected column and is only meaningful at the minting width.
    Row { row: RawRowId, col: usize },
}

/// One endpoint of a projected selection: where it sits in the plan in force
/// right now, plus the identity used to place it again after a rebuild.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProjectedSelectionEndpoint {
    /// `(document_row, projected_col)` against `ProjectedSelection::plan_revision`.
    point: (usize, usize),
    anchor: ProjectedSelectionAnchor,
}

impl ProjectedSelectionEndpoint {
    fn from_raw_slice(document_row: usize, slice: &RawSlice, offset: usize) -> Option<Self> {
        let origin = slice.origin?;
        if !origin.row.is_tracked() || offset >= slice.len {
            return None;
        }
        Some(Self {
            point: (document_row, slice.view_col_start.checked_add(offset)?),
            anchor: ProjectedSelectionAnchor::Cell(RawCellOrigin {
                row: origin.row,
                col: origin.col_start.checked_add(offset)?,
            }),
        })
    }
}

pub use jterm_engine::osc5522::{
    FrostReadKind as ClipboardReadKind, FrostReadRequest as ClipboardReadRequest,
};

#[derive(Clone)]
pub struct CommandZone {
    /// Stable per-terminal identity. Zone *indices* shift whenever scrollback
    /// trimming drops old zones, so anything that remembers a zone across
    /// frames (block selection) must key on this instead.
    pub id: u64,
    pub prompt_start: usize,
    pub command_start: Option<usize>,
    pub output_start: Option<usize>,
    /// First output column on [`Self::output_start`]. Commands normally start
    /// at column zero; idle asynchronous output may begin beside the prompt.
    pub(crate) output_start_col: usize,
    pub output_end: Option<usize>,
    pub exit_code: Option<i32>,
    /// The executed command line; `None` for background zones (empty prompt).
    pub command: Option<String>,
    /// Wall-clock run time: the shell-reported `duration`/`duration_ms` param
    /// when `D` carried one (shell-measured beats locally measured — family
    /// rule), else the locally timed `C`→`D` span; `None` without either.
    pub duration_ms: Option<u64>,
    /// Unix wall-clock milliseconds when `D` arrived. Rendered on the
    /// selected block's badge and in the Markdown export.
    pub finished_at_ms: Option<u64>,
    /// [`Self::command`] is incomplete: either the shell reported
    /// `cmd_truncated=`, or Frost's bounded capture retained only a safe prefix
    /// (including the fail-closed unavailable placeholder). It is not safe to
    /// re-run; copying is still fine.
    pub command_truncated: bool,
    /// [`Self::command`] came from exact OSC 133 command metadata rather than
    /// prompt-row reconstruction. Task validation replay requires this.
    pub command_exact: bool,
    /// Working directory the command ran in: the shell's OSC 133 `cwd`/
    /// `cwd_url` param when one arrived, else the OSC 7 cwd at `D`.
    pub cwd: Option<String>,
    /// Output text snapshotted at finalization (`D`, or the stale-lifecycle
    /// close at the next `A`), with the same extraction and 1 MiB cap as the
    /// live path; the flag is "rows were dropped by the cap". `Some` only for
    /// non-blank output. This is what keeps copy/Markdown working after the
    /// zone's rows fall out of scrollback (ember's captured-output rule);
    /// `None` once the [`TerminalState::MAX_CAPTURED_OUTPUT_BYTES`] budget
    /// evicted it, in which case live extraction is the fallback.
    pub captured_output: Option<(String, bool)>,
    pub captured_annotations: Option<Arc<ArchiveAnnotations>>,
    pub output_source: Option<CapturedExecutionSource>,
    pub(crate) source_shell_id: Option<String>,
    /// Display-only bounded preview, cached with this stable finalized zone.
    pub output_preview: String,
    /// A non-blank [`Self::captured_output`] snapshot was actually discarded
    /// by the aggregate byte budget. Scrollback trimming does not set this:
    /// retained snapshots remain authoritative after their live rows vanish.
    pub(crate) captured_output_evicted: bool,
    /// Whether the matching OSC 133 `C` command-start mark was observed.
    /// Stored independently of row anchors so scrollback eviction cannot
    /// downgrade lifecycle evidence.
    pub(crate) start_mark_seen: bool,
    /// Evidence that closed this zone. This is orthogonal to `exit_code`: a
    /// boundary-inferred close stays unknown, while a shell-reported `D` may
    /// itself omit an exit status.
    pub(crate) completion_provenance: crate::block_mode::CompletionProvenance,
    /// The zone's rows were trimmed out of scrollback. The entry stays (id,
    /// metadata, snapshot — v2 dropped the whole zone here) but all row
    /// fields are meaningless: `prompt_start` is clamped to 0 and the
    /// `Option` rows are `None`. Row consumers (stripes, gutter, markers,
    /// prompt jumps, reveal) must skip such zones.
    pub rows_evicted: bool,
}

impl CommandZone {
    fn captured_bytes(&self) -> usize {
        self.captured_output
            .as_ref()
            .map_or(0, |(text, _)| text.len())
            + self
                .captured_annotations
                .as_deref()
                .map_or(0, ArchiveAnnotations::retained_bytes)
    }

    fn retire_capture(&mut self) -> usize {
        let bytes = self.captured_bytes();
        self.captured_output = None;
        self.captured_annotations = None;
        self.captured_output_evicted = true;
        self.output_preview.clear();
        bytes
    }
}

// Keep the original semantic trace stable. Source records have separate
// tests for byte positions and identities across read boundaries.
impl std::fmt::Debug for CommandZone {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CommandZone")
            .field("id", &self.id)
            .field("prompt_start", &self.prompt_start)
            .field("command_start", &self.command_start)
            .field("output_start", &self.output_start)
            .field("output_start_col", &self.output_start_col)
            .field("output_end", &self.output_end)
            .field("exit_code", &self.exit_code)
            .field("command", &self.command)
            .field("duration_ms", &self.duration_ms)
            .field("finished_at_ms", &self.finished_at_ms)
            .field("command_truncated", &self.command_truncated)
            .field("command_exact", &self.command_exact)
            .field("cwd", &self.cwd)
            .field("captured_output", &self.captured_output)
            .field("output_preview", &self.output_preview)
            .field("captured_output_evicted", &self.captured_output_evicted)
            .field("start_mark_seen", &self.start_mark_seen)
            .field("completion_provenance", &self.completion_provenance)
            .field("rows_evicted", &self.rows_evicted)
            .finish()
    }
}

#[derive(Clone, Debug)]
struct FinishedOutputProvenance {
    range: FinishedOutputRange,
    row_ids: Vec<RawRowId>,
}

#[derive(Clone, Copy, Debug)]
struct FinishedOutputOwner {
    zone_id: u64,
    start: usize,
    end: usize,
}

/// Export-facing output state for one retained command zone.
///
/// Unlike [`TerminalState::zone_output_text_capped`], this preserves the
/// distinction between genuinely blank output and non-blank output whose
/// captured snapshot was budget-evicted after its live rows disappeared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ZoneOutputExport {
    Available { text: String, truncated: bool },
    Empty,
    Unavailable,
}

/// Fixed-size, content-free summary of accepted native lifecycle changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct WatchBatch {
    pub starts: u8,
    pub boundary: bool,
    pub interrupted: bool,
    pub ended: bool,
    pub fragmented: bool,
}

#[derive(Clone, Debug, Default)]
enum ZoneState {
    #[default]
    Idle,
    PromptStarted(usize),
    CommandStarted(usize, usize),
    OutputStarted(usize, usize, usize),
}

/// Everything [`TerminalState::clear_completed_blocks`] removed, kept so an
/// explicit undo can rebuild it. Single-level: only a clear that actually
/// removed blocks replaces the stash, so a reflexive second Clear Blocks
/// cannot destroy the snapshot (anvil's cleared-stash rule). The bounds are
/// the buffer's own caps: at most [`MAX_COMMAND_ZONES`] zones,
/// `max_scrollback` retained rows, one grid of blanked rows, and the Kitty
/// cache's image-memory budget.
struct ClearedBlocksSnapshot {
    /// Drained scrollback prefix in original row order, keeping each row's
    /// [`RawRowId`] so restored output provenance still validates.
    scrollback: RetainedHistory<ScrollbackLine>,
    /// Blanked grid rows as compressed lines (original row ids, top to
    /// bottom). Undo prepends them as scrollback rather than rewriting grid
    /// cells that output produced since the clear may already occupy.
    grid_rows: RetainedHistory<ScrollbackLine>,
    zones: VecDeque<CommandZone>,
    provenance: HashMap<u64, FinishedOutputProvenance>,
    captured_output_bytes: usize,
    /// Placements anchored before the live lifecycle at clear time, plus the
    /// image data they referenced. Both return with their original absolute
    /// rows, which name the same text again once the rows are back.
    placements: Vec<KittyPlacement>,
    images: Vec<(u32, KittyImage)>,
}

const MAX_CAPTURED_COMMAND_BYTES: usize = 16 * 1024;
const MAX_PENDING_COMPLETED_COMMANDS: usize = 32;
const MAX_CONSUMED_EXECUTION_IDS: usize = 256;
/// Decoded byte ceiling for an OSC 7 working directory. The same 4 KiB the
/// OSC 133 `cwd` param uses, which is also Linux's own pathname limit.
#[cfg(test)]
const MAX_OSC7_CWD_BYTES: usize = jterm_core::execution_journal::MAX_CWD_BYTES;
/// Bound on retained finalized OSC 133 zones; the push path and the
/// undo-clear restore both evict the oldest beyond it.
const MAX_COMMAND_ZONES: usize = 256;
const UNAVAILABLE_COMMAND_TEXT: &str = "<command unavailable>";

/// Bounded command text reconstructed at OSC 133 `C`.
///
/// `truncated` covers both a real byte-cap cut and the fail-closed placeholder
/// used when a `C` lifecycle exists but neither metadata nor retained rows can
/// supply its command. In both cases recall must refuse the stored text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CommandCapture {
    text: String,
    truncated: bool,
}

impl CommandCapture {
    fn unavailable() -> Self {
        Self {
            text: UNAVAILABLE_COMMAND_TEXT.to_string(),
            truncated: true,
        }
    }

    /// Preserve a real non-blank prefix. A truncated all-whitespace prefix
    /// cannot identify a command and would still classify as Background, so
    /// make the uncertainty explicit and non-executable instead.
    fn ensure_command_identity(mut self) -> Self {
        if self.truncated && self.text.trim().is_empty() {
            self.text = UNAVAILABLE_COMMAND_TEXT.to_string();
        }
        self
    }

    fn push_char(&mut self, character: char) -> bool {
        if self.text.len().saturating_add(character.len_utf8()) > MAX_CAPTURED_COMMAND_BYTES {
            self.truncated = true;
            return false;
        }
        self.text.push(character);
        true
    }
}

/// Visible asynchronous output observed after OSC 133 `B` while the prompt
/// was still clean. It is finalized only by the next `A`, matching
/// Anvil/Forge; a local edit keeps the bytes already observed but prevents
/// later echo/completion text from joining the block. Raw bytes live in a
/// bounded ring independent of the grid, so resize and scrollback eviction
/// cannot rewrite or erase the pending result.
#[derive(Clone, Debug)]
struct IdleBackgroundRawChunk {
    bytes: Vec<u8>,
    start: usize,
    splittable_ascii: bool,
}

impl IdleBackgroundRawChunk {
    fn len(&self) -> usize {
        self.bytes.len().saturating_sub(self.start)
    }
}

#[derive(Clone, Debug)]
struct IdleBackgroundOutput {
    initial_col: usize,
    columns: usize,
    start_row: usize,
    start_row_id: Option<RawRowId>,
    start_col: usize,
    last_row: usize,
    last_row_id: Option<RawRowId>,
    last_col_end: usize,
    anchor_started: bool,
    rows_evicted: bool,
    raw_chunks: VecDeque<IdleBackgroundRawChunk>,
    raw_len: usize,
    raw_truncated: bool,
}

impl IdleBackgroundOutput {
    const CHUNK_BYTES: usize = 4 * 1024;

    fn new(start_row: usize, start_col: usize, columns: usize) -> Self {
        Self {
            initial_col: start_col,
            columns,
            start_row,
            start_row_id: None,
            start_col,
            last_row: start_row,
            last_row_id: None,
            last_col_end: start_col,
            anchor_started: false,
            rows_evicted: false,
            raw_chunks: VecDeque::new(),
            raw_len: 0,
            raw_truncated: false,
        }
    }

    /// Append one token emitted by the live parser. Whole-token chunk
    /// eviction prevents the ring head from landing inside CSI/UTF-8, while
    /// omitting terminal control strings ensures their private payload can
    /// never become visible merely because older bytes were evicted.
    fn append(&mut self, input: &[u8], limit: usize) {
        if input.is_empty() {
            return;
        }

        if input.starts_with(b"\x1b")
            && matches!(input.get(1), Some(b']' | b'P' | b'X' | b'^' | b'_'))
        {
            return;
        }

        if limit == 0 {
            self.raw_truncated = true;
            self.raw_chunks.clear();
            self.raw_len = 0;
            return;
        }

        let splittable_ascii = input.iter().all(|byte| (0x20..=0x7e).contains(byte));
        if input.len() > limit {
            self.raw_truncated = true;
            self.raw_chunks.clear();
            self.raw_len = 0;
            // Only plain printable ASCII is safe to split within a parser
            // token. An oversized escape token is discarded atomically.
            if splittable_ascii {
                for piece in input[input.len() - limit..].chunks(Self::CHUNK_BYTES) {
                    self.append_chunk(piece, true, limit);
                }
            }
            return;
        }

        if splittable_ascii {
            for piece in input.chunks(Self::CHUNK_BYTES) {
                self.append_chunk(piece, true, limit);
            }
        } else {
            self.append_chunk(input, false, limit);
        }
    }

    fn append_chunk(&mut self, input: &[u8], splittable_ascii: bool, limit: usize) {
        while self.raw_len.saturating_add(input.len()) > limit {
            let overflow = self.raw_len + input.len() - limit;
            let Some(front) = self.raw_chunks.front_mut() else {
                break;
            };
            let front_len = front.len();
            if front.splittable_ascii && overflow < front_len {
                front.start += overflow;
                self.raw_len -= overflow;
                self.raw_truncated = true;
                break;
            }
            self.raw_chunks.pop_front();
            self.raw_len = self.raw_len.saturating_sub(front_len);
            self.raw_truncated = true;
        }

        let append_to_back = self
            .raw_chunks
            .back()
            .is_some_and(|back| back.bytes.len().saturating_add(input.len()) <= Self::CHUNK_BYTES);
        if append_to_back {
            let back = self
                .raw_chunks
                .back_mut()
                .expect("back chunk was just observed");
            back.bytes.extend_from_slice(input);
            // A mixed-token chunk remains safe to evict atomically from its
            // parser-token boundary, but only an all-printable-ASCII chunk is
            // safe to trim at an arbitrary byte offset.
            back.splittable_ascii &= splittable_ascii;
        } else {
            self.raw_chunks.push_back(IdleBackgroundRawChunk {
                bytes: input.to_vec().into_boxed_slice().into_vec(),
                start: 0,
                splittable_ascii,
            });
        }
        self.raw_len += input.len();
    }

    fn raw_bytes(&self) -> Vec<u8> {
        let mut raw = Vec::with_capacity(self.raw_len);
        for chunk in &self.raw_chunks {
            raw.extend_from_slice(&chunk.bytes[chunk.start..]);
        }
        raw
    }
}

/// Decode retained terminal bytes without inventing U+FFFD glyphs that the
/// live decoder never painted. Valid scalars survive (including a genuine
/// encoded U+FFFD); malformed and incomplete byte runs are dropped and mark
/// the snapshot truncated.
fn decode_utf8_without_replacement(input: &[u8]) -> (String, bool) {
    let mut output = String::with_capacity(input.len());
    let mut remaining = input;
    let mut invalid = false;
    while !remaining.is_empty() {
        match std::str::from_utf8(remaining) {
            Ok(valid) => {
                output.push_str(valid);
                break;
            }
            Err(error) => {
                let valid = error.valid_up_to();
                output.push_str(
                    std::str::from_utf8(&remaining[..valid])
                        .expect("Utf8Error::valid_up_to prefix must be valid"),
                );
                // Do not simply delete malformed bytes: bytes on either side
                // could then join into an ANSI/OSC introducer that never
                // existed in the live stream. NUL is ignored by both the live
                // terminal and our plain renderer, but safely breaks such a
                // sequence (for example ESC, invalid, "[2J").
                output.push('\0');
                invalid = true;
                let skipped = error
                    .error_len()
                    .unwrap_or_else(|| remaining.len().saturating_sub(valid));
                remaining = &remaining[valid.saturating_add(skipped)..];
            }
        }
    }
    (output, invalid)
}

fn has_effective_typeahead(input: &[u8]) -> bool {
    input.iter().any(|byte| !matches!(byte, 0x03 | 0x04))
}

fn has_input_after_submission(input: &[u8]) -> bool {
    let Some(first) = input.iter().position(|byte| matches!(byte, b'\r' | b'\n')) else {
        return false;
    };
    let mut next = first + 1;
    if next < input.len() && matches!((input[first], input[next]), (b'\r', b'\n') | (b'\n', b'\r'))
    {
        next += 1;
    }
    has_effective_typeahead(&input[next..])
}

/// Whether Agent is allowed to submit a reviewed command to this terminal.
///
/// `Ready` deliberately requires OSC 133's prompt-end marker. Guessing from a
/// cursor shape or process name is not sufficient: either can also be true
/// while a foreground program owns the PTY.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentPromptStatus {
    Ready,
    Busy,
    InputNotEmpty,
    UnsafeCommand,
    ShellIntegrationUnavailable,
}

impl AgentPromptStatus {
    pub fn is_ready(self) -> bool {
        self == Self::Ready
    }

    pub fn blocked_message(self) -> &'static str {
        match self {
            Self::Ready => "Agent command is ready to run",
            Self::Busy => "Agent command not run: the terminal is busy",
            Self::InputNotEmpty => {
                "Agent command not run: the prompt already contains input; use a fresh empty prompt"
            }
            Self::UnsafeCommand => {
                "Agent command not run: reviewed text contains unsafe invisible or control characters"
            }
            Self::ShellIntegrationUnavailable => {
                "Agent command not run: waiting for an OSC 133 shell prompt"
            }
        }
    }
}

#[derive(Clone, Debug)]
struct ArmedAgentExecution {
    generation: u64,
    prompt_generation: u64,
    command: String,
}

#[derive(Clone, Debug)]
struct ActiveAgentExecution {
    generation: u64,
    execution_id: Option<String>,
}

/// The four identity slots one OSC 133 `C` packet must carry before a
/// completed command can name an exact journal Start.
///
/// Held as one value rather than four separate options because that is the
/// contract: `ExecutionLifecycle::from_command_meta` refuses unless all four
/// arrived together, and keeping the pieces apart would invite a later `D` —
/// which carries none of the last three — to fill whatever the Start left out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartLifecycle {
    /// jsh's execution id, already through `is_valid_jsh_execution_id`.
    pub id: String,
    /// The shell session that owns this execution, already through
    /// `is_valid_jsh_session_id`.
    pub session_id: String,
    /// Shell-local sequence number of this exact Start generation.
    pub seq: u64,
    /// Wall-clock start the shell recorded on its own journal Start.
    pub started_at_ms: u64,
}

#[derive(Clone, Debug)]
struct CompletedCommandMetadata {
    exit_code: Option<i32>,
    duration_ms: Option<u64>,
    command_cwd: Option<String>,
    execution_id: Option<String>,
    /// The Start identity captured at `C`, when the shell supplied a complete
    /// one. Never assembled at `D`.
    lifecycle: Option<StartLifecycle>,
    agent_generation: Option<u64>,
    completion_provenance: crate::block_mode::CompletionProvenance,
}

#[cfg_attr(not(any(test, feature = "native-grapheme-stable")), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeGraphemeLayout {
    StableWidth,
    InRowGrowth,
    InRowRetraction,
    ReversibleWidth,
    ReversibleWrap,
}

#[cfg_attr(not(feature = "native-grapheme-stable"), allow(dead_code))]
enum NativeRichInput {
    Legacy(Box<jterm_engine::native_graphemes::NativeGraphemeInput>),
    Retraction(
        Box<
            jterm_engine::frost_retraction::RetractionInput<native_retraction::OwnershipCheckpoint>,
        >,
    ),
}

struct NativeRichState {
    input: NativeRichInput,
    pending_refusal: Option<jterm_engine::frost_retraction::PlacementRefusal>,
    pending_error: Option<jterm_engine::native_graphemes::AdmissionError>,
    scope: std::num::NonZeroU64,
    report: jterm_engine::native_graphemes::FeedReport,
    layout: NativeGraphemeLayout,
}
pub struct TerminalState {
    native_rich: Option<Box<NativeRichState>>,
    native_rich_enabled: bool,
    // Keep the chosen profile available during the feed's temporary state move.
    native_wrap_growth_enabled: bool,
    native_owner_incarnation: Option<std::num::NonZeroU64>,
    native_owner_epoch: Option<u64>,
    /// Current admitted native input owner, independent of terminal resets.
    host_input_focused: bool,
    #[cfg(test)]
    replay_legacy_alternate: bool,
    pub vt: jterm_engine::native_terminal::NativeTerminal,
    pub scrollback: RetainedHistory<ScrollbackLine>,
    pub selection: Option<Selection>,
    projected_selection: Option<ProjectedSelection>,
    word_selection_origin: Option<(u64, Option<Selection>, Option<ProjectedSelection>)>,
    inline_text_selection: Option<InlineTextSelection>,
    selection_link_text: Option<(String, String)>,
    pub scroll_offset: usize,
    /// Rows an app asked to erase with ED 3 while the viewport was scrolled
    /// back, held until the viewport returns to the live bottom.
    pending_saved_line_purge: usize,
    /// The active projected reader owns a separate offset (including sub-row
    /// holds); the legacy raw offset cannot decide whether ED 3 may erase it.
    projected_saved_lines_held: bool,
    /// Monotonic count of rows appended to scrollback, used to tell whether the
    /// provisional alternate-screen snapshot is still the tail.
    scrollback_pushes: u64,
    /// Certifies ordinary whole-grid upward scrolls for bounded plan reuse.
    full_screen_scroll_revision: u64,
    /// The alternate screen's superseding snapshot: `(rows, pushes)` recorded
    /// when it was appended. Replaced by the next synchronized frame, and left
    /// as permanent history once the alternate screen ends or the app scrolls
    /// real rows in behind it.
    provisional_alt_snapshot: Option<(usize, u64)>,
    max_scrollback: usize,
    inline_cli_launch_floor: Option<usize>,
    inline_cli_command_scope: Option<(u64, usize)>,
    disable_alt_screen: bool,
    viewport_pixel_width: u32,
    viewport_pixel_height: u32,

    saved_primary_global_bg: Color,
    saved_primary_colors: DynamicColorState,

    // One engine owner; Frost retains ingest/query policy and RIS retention.
    titles: FrostTitleState,
    /// Working directory the child reported through OSC 7, if any. Without it
    /// the cwd comes only from `/proc/<pid>/cwd`, which is the *local* shell's
    /// directory and therefore always wrong once the pane is running ssh.
    current_working_dir: Option<String>,
    /// A bounded directory reported for the current idle shell, retired at execution.
    /// Kept separate from command-start attribution and the sticky OSC 7 cache.
    organism_idle_cwd: Option<String>,

    // Global background color set by vim (CSI ... m)
    pub global_bg: Color,

    // Sole live byte scanner. Host semantic/capture policy stays below.

    // IME support
    pub ime_enabled: bool,
    pub preedit_text: String,
    /// Byte range within `preedit_text` the IME marks as the active cursor /
    /// selection, used to highlight it in the over-the-spot overlay.
    pub preedit_selection: Option<std::ops::Range<usize>>,

    // Output buffer for DSR/CPR responses to be sent back to PTY
    pub output_buffer: Vec<u8>,

    osc5522: jterm_engine::osc5522::FrostOsc5522,

    // Kitty graphics protocol support
    pub kitty_graphics: KittyGraphicsState,

    // P4 优化：行版本化追踪
    pub grid_version: u64, // 全局网格版本号
    native_wheel_generation: Option<u64>,
    pub row_versions: Vec<u64>, // 每行的修改版本号

    // Cached visible cells to avoid per-frame cloning
    visible_cells_cache: Option<VisibleCellsCache>,
    frame_revision: u64,
    frame_layout: u64,
    #[cfg(test)]
    original_visible_cells_cache: Option<OriginalVisibleCellsCache>,
    /// Monotonic revision of retained-history membership/identity.
    history_revision: u64,
    /// Identity projection cache. Its key includes every viewport and raw-row
    /// structural input; cell contents continue to use `grid_version`.
    projected_viewport_cache: Option<ProjectedViewportCache>,
    projection_display_rows: Option<usize>,
    projection_plan_cache: Option<ProjectionPlanCache>,
    projection_failure: Option<ProjectionUnavailable>,
    projection_scroll_guard: crate::relative_scroll_admission::ScrollGuard,
    history_projection_budget_cache:
        std::cell::RefCell<Option<projection_budget::HistoryAdmissionCache>>,
    raw_projection_budget_cache: Option<projection_budget::RawAdmissionCache>,
    projection_material_failure: Option<(ProjectedViewportCacheKey, ProjectionUnavailable)>,
    projection_budget_cache: Option<projection_budget::AdmissionCache>,
    projection_failure_cache: Option<(ProjectionPlanCacheKey, u64, usize, ProjectionUnavailable)>,
    next_projected_view_revision: u64,
    next_projection_plan_revision: u64,

    // OSC 8 hyperlink tracking. Cells retain only the compact terminal-local
    // key; targets live in this bounded interner and are revalidated when
    // materialized into clickable view spans.
    osc8: FrostHyperlinkTable,

    // Synchronized output (mode 2026): suppress rendering until mode is cleared
    last_archived_screen_snapshot: Vec<String>,
    last_synced_primary_screen_snapshot: Vec<String>,

    // Shared owner of admitted OSC 52 writes and bounded FIFO read effects.
    pub osc52: jterm_engine::clipboard::Osc52Clipboard,

    // OSC 133 shell integration: command zones for prompt navigation
    pub command_zones: VecDeque<CommandZone>,
    finished_output_provenance: HashMap<u64, FinishedOutputProvenance>,
    finished_output_owners: HashMap<RawRowId, Vec<FinishedOutputOwner>>,
    /// Next [`CommandZone::id`]; monotonic for the life of the terminal.
    next_zone_id: u64,
    completed_history_revision: u64,
    current_zone_state: ZoneState,
    /// Bounded evidence that OSC 133 A really began at column zero.
    spacing_prompt_rows: VecDeque<RawRowId>,
    watch_generation: Option<u64>,
    watch_batch: WatchBatch,
    /// Exact cursor column at OSC 133 `B`, after the prompt finished drawing.
    /// The existing zone model stores only rows for navigation; Agent needs
    /// the column as well so prompt text cannot be mistaken for command text.
    current_command_start_col: Option<usize>,
    /// Furthest row on which command-line echo wrote a character after `B`.
    /// This catches text to the right of a cursor moved backwards by readline.
    current_command_extent_row: Option<usize>,
    /// First captured column on the OSC 133 `C` row. Initialized from the
    /// cursor at `C`, then lowered when output moves left and paints there.
    current_output_start_col: Option<usize>,
    current_output_start_row_id: Option<RawRowId>,
    /// Furthest absolute row on which output wrote a character after `C`.
    /// The `D`/next-`A` cursor row alone is not enough: output without a final
    /// newline leaves the cursor on the last output row, which must be included
    /// in the otherwise end-exclusive captured range.
    current_output_extent_row: Option<usize>,
    current_output_extent_col: Option<usize>,
    current_output_extent_row_id: Option<RawRowId>,
    /// Once local input is accepted for this prompt, approval stays blocked
    /// until a fresh `B`. This closes the write-before-echo race.
    agent_prompt_input_tainted: bool,
    /// A CR/LF was already admitted for the current editable prompt, but OSC
    /// 133 C has not arrived yet. A later write in this window is typeahead
    /// for a future prompt rather than another ordinary edit.
    prompt_submission_pending: bool,
    /// Ctrl-C was admitted while editing the current prompt. Unlike a redraw,
    /// the next A/B then represents a deliberate cancellation and may start
    /// clean unless effective bytes followed the interrupt as typeahead.
    prompt_cancel_pending: bool,
    /// A primary-screen program took over geometry during this execution.
    /// Retired by the next primary prompt, not by toggling its modes back off.
    chat_native_takeover: bool,
    /// Independent prompt-edit gate for idle asynchronous output. Agent input
    /// deliberately does not taint Agent identity, but its echo still must not
    /// become a commandless background block.
    idle_prompt_input_dirty: bool,
    /// Input accepted outside the editable B..C window may survive as shell
    /// typeahead. Carry the conservative taint into the next `B`.
    pending_prompt_typeahead: bool,
    idle_background_output: Option<IdleBackgroundOutput>,
    /// Monotonic identity of the current OSC 133 prompt.
    agent_prompt_generation: u64,
    /// Reviewed command waiting for the next exact OSC 133 `C` transition.
    armed_agent_execution: Option<ArmedAgentExecution>,
    /// Reviewed command whose exact `C` was accepted and whose `D` is pending.
    active_agent_execution: Option<ActiveAgentExecution>,
    /// Bounded command captured at `C`, preferring jsh's `cmdline_url`
    /// metadata. A real lifecycle always stores a non-blank identity here
    /// unless the command itself was exactly blank.
    current_command_text: Option<String>,
    /// Whether [`Self::current_command_text`] came from exact OSC 133
    /// command metadata rather than prompt-row reconstruction. Only
    /// metadata-exact commands may authorize task validation replay.
    current_command_exact: bool,

    // OSC 10/11/12 dynamic colors
    colors: DynamicColorState,
    /// The host theme's default foreground, background and cursor colours,
    /// pushed in by [`Self::set_default_colors`]. Colour queries report these
    /// until an explicit OSC 10/11/12 set overrides them; a reply of fixed
    /// white-on-black made light-theme users look dark to every app that
    /// picks its palette from OSC 11.
    theme_default_colors: DefaultColors,
    /// The host theme's 16 ANSI colours, answered by OSC 4 queries for indexes
    /// that no OSC 4 set has overridden. `None` falls back to xterm's table.
    theme_ansi_colors: Option<[(u8, u8, u8); 16]>,
    /// Terminator of the OSC packet being dispatched. xterm and VTE answer a
    /// query with the terminator it arrived with, and clients that wait for a
    /// BEL-terminated reply (they sent BEL) time out on an ST one.
    osc_reply_terminator: &'static [u8],

    /// Only valid for the current alternate screen. Never authorizes a clipboard read.
    pub(crate) codex_state: Option<jterm_engine::osc::CodexState>,
    // OSC 9/777 pending notifications
    pub pending_notifications: Vec<(String, String)>,

    /// Commands finished per OSC 133 `D`, with their text reconstructed from
    /// the buffer. Bounded; drained by the AI agent panel each PTY batch.
    pub pending_completed_commands: std::collections::VecDeque<CompletedCommand>,
    /// jsh execution id announced by the most recent OSC 133 params.
    current_command_id: Option<String>,
    /// Execution id carried specifically by OSC 133 `C`. Kept separate from
    /// [`Self::current_command_id`], which may have been announced earlier on
    /// `A`/`B`, so D correlation can prefer C and then fall back to the prompt
    /// identity without accepting a stale id.
    current_command_start_id: Option<String>,
    /// The complete Start identity announced by OSC 133 `C`: the execution id
    /// plus the session, sequence and start timestamp that pin which journal
    /// Start generation it names. Captured once at `C` and cleared with
    /// [`Self::current_command_start_id`]; `D` may only be compared against
    /// it, never used to build one, because jsh's `D` packet carries none of
    /// the last three slots and a completion that supplied them would be
    /// naming a Start this terminal never saw.
    current_command_start_lifecycle: Option<StartLifecycle>,
    shell_marker_clock: ShellMarkerClock,
    output_stream: Option<uuid::Uuid>,
    running_output_source: Option<RunningExecutionSource>,
    current_output_head_dropped: bool,
    /// Scrollback rows trimmed from the front that [`Self::command_zones`] has
    /// not been rebased for yet. Non-zero only inside one ingest batch or one
    /// trimming call; every path that can observe a zone's rows settles it
    /// first, so no reader ever sees a stale anchor.
    pending_zone_row_trim: usize,
    /// Recently consumed shell execution ids. Command zones retain a distinct
    /// UI id, so this bounded tombstone deque prevents a delayed duplicate D
    /// from being adopted by a later anonymous lifecycle after the original
    /// completion has already been drained.
    consumed_execution_ids: VecDeque<String>,
    /// When the currently executing command began (OSC 133 `C`), so the
    /// finished record can carry a wall-clock duration.
    current_command_started_at: Option<std::time::Instant>,
    /// Working directory reported by an OSC 133 `cwd`/`cwd_url` param during
    /// the current prompt lifecycle (reset at `A`, consumed at `D`).
    current_command_cwd: Option<String>,
    /// The current command line is incomplete: shell `cmd_truncated=` or the
    /// terminal's bounded/unavailable capture. Carried into the zone at `D`.
    current_command_truncated: bool,
    /// Total bytes of all zones' [`CommandZone::captured_output`] snapshots,
    /// kept under [`Self::MAX_CAPTURED_OUTPUT_BYTES`] by
    /// [`Self::enforce_captured_output_budget`].
    captured_output_bytes: usize,
    /// Blocks removed by the most recent [`Self::clear_completed_blocks`],
    /// kept as data so an explicit undo can rebuild them. Single-level:
    /// replaced by the next clear that removes blocks; consumed by undo.
    cleared_blocks: Option<ClearedBlocksSnapshot>,
}

/// One OSC 133 command lifecycle captured for the AI agent: the typed
/// command line, its exit code (when the shell reported one), and a bounded
/// sample of its output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletedCommand {
    pub command: String,
    /// Working directory observed during this command's A/B/C lifecycle.
    /// Never filled from D's destination or the current directory at finish.
    pub command_cwd: Option<String>,
    pub exit_code: Option<i32>,
    pub output: String,
    /// jsh correlation id from an OSC 133 `id=`/`execution_id=` param.
    pub id: Option<String>,
    /// The exact journal Start this completion belongs to, when OSC 133 `C`
    /// carried all four identity slots. Durable output may be written only
    /// against this; [`Self::id`] alone can come from a `D` that named an
    /// execution no `C` here ever started.
    pub lifecycle: Option<StartLifecycle>,
    /// Internal, one-shot Agent approval identity. PTY output cannot choose
    /// this value; it is attached only after an armed command exactly matches
    /// the command captured at OSC 133 `C` (and C/D ids agree when present).
    pub agent_generation: Option<u64>,
    /// Whether the shell reported an output region for this command.
    pub output_available: bool,
    /// The captured output hit the byte cap.
    pub truncated: bool,
    /// Bytes retained (row-reconstructed capture, equals `output.len()`).
    pub total_bytes: usize,
    /// Wall-clock run time from OSC 133 `C` (execution start) to `D`. None
    /// when the shell never reported an execution phase.
    pub duration_ms: Option<u64>,
    /// Evidence that closed the lifecycle. Consumers must not persist or
    /// notify a boundary-inferred event as though the shell reported `D`.
    pub completion_provenance: crate::block_mode::CompletionProvenance,
}

impl TerminalState {
    fn initial_protocol_modes() -> TerminalModes {
        jterm_engine::native_reset::frost_initial_modes()
    }

    pub fn new(cols: usize, rows: usize) -> Self {
        let (cols, rows) = clamp_terminal_dimensions(cols, rows);
        let mut screen = ScreenState::new_frost_legacy(rows, cols);
        screen.enable_extended_rendition();
        let mut parser = Parser::with_bounded_profile(
            ParserLimits {
                pending_bytes: MAX_PENDING_ESCAPE,
                kitty_recovery_bytes: jterm_core::kitty_graphics::MAX_CONTROL_BYTES,
            },
            ParserProfile::FrostLegacyV1,
        )
        .expect("fixed Frost parser limits are valid");
        parser.enable_inline_media_packets();
        TerminalState {
            native_rich: None,
            native_rich_enabled: false,
            native_wrap_growth_enabled: false,
            native_owner_incarnation: None,
            native_owner_epoch: None,
            host_input_focused: false,
            #[cfg(test)]
            replay_legacy_alternate: false,
            vt: jterm_engine::native_terminal::NativeTerminal::adopt(
                jterm_engine::native_terminal::NativeProfile::FrostLegacy,
                screen,
                ProtocolState::with_modes(Self::initial_protocol_modes()),
                parser,
            ),

            scrollback: RetainedHistory::default(),
            selection: None,
            projected_selection: None,
            word_selection_origin: None,
            inline_text_selection: None,
            selection_link_text: None,
            scroll_offset: 0,
            pending_saved_line_purge: 0,
            projected_saved_lines_held: false,
            scrollback_pushes: 0,
            full_screen_scroll_revision: 0,
            provisional_alt_snapshot: None,
            max_scrollback: 10000,
            inline_cli_launch_floor: None,
            inline_cli_command_scope: None,
            disable_alt_screen: false,
            viewport_pixel_width: (cols as u32).saturating_mul(8),
            viewport_pixel_height: (rows as u32).saturating_mul(16),
            saved_primary_global_bg: Color::Default,
            saved_primary_colors: DynamicColorState::default(),
            titles: FrostTitleState::default(),
            current_working_dir: None,
            organism_idle_cwd: None,
            global_bg: Color::Default,

            ime_enabled: false,
            preedit_text: String::new(),
            preedit_selection: None,

            output_buffer: Vec::new(),
            osc5522: Default::default(),
            kitty_graphics: KittyGraphicsState::new(),
            grid_version: 1,
            // IMPORTANT: row_versions must match grid.rows(), not the parameter 'rows'
            // This ensures dirty tracking works correctly even with scrollback
            native_wheel_generation: Some(1),
            row_versions: vec![1; rows], // Use 'rows' here since grid.rows() == rows at init
            visible_cells_cache: None,
            frame_revision: 0,
            frame_layout: 0,
            #[cfg(test)]
            original_visible_cells_cache: None,
            history_revision: 1,
            projected_viewport_cache: None,
            projection_display_rows: None,
            projection_plan_cache: None,
            projection_failure: None,
            projection_scroll_guard: crate::relative_scroll_admission::ScrollGuard::default(),
            history_projection_budget_cache: std::cell::RefCell::new(None),
            raw_projection_budget_cache: None,
            projection_material_failure: None,
            projection_budget_cache: None,
            projection_failure_cache: None,
            next_projected_view_revision: 1,
            next_projection_plan_revision: 1,
            osc8: FrostHyperlinkTable::default(),

            last_archived_screen_snapshot: Vec::new(),
            last_synced_primary_screen_snapshot: Vec::new(),
            osc52: jterm_engine::clipboard::Osc52Clipboard::default(),

            command_zones: VecDeque::new(),
            finished_output_provenance: HashMap::new(),
            finished_output_owners: HashMap::new(),
            next_zone_id: 0,
            completed_history_revision: 0,
            current_zone_state: ZoneState::default(),
            spacing_prompt_rows: VecDeque::new(),
            watch_generation: Some(0),
            watch_batch: WatchBatch::default(),
            current_command_start_col: None,
            current_command_extent_row: None,
            current_output_start_col: None,
            current_output_start_row_id: None,
            current_output_extent_row: None,
            current_output_extent_col: None,
            current_output_extent_row_id: None,
            agent_prompt_input_tainted: false,
            prompt_submission_pending: false,
            prompt_cancel_pending: false,
            chat_native_takeover: false,
            idle_prompt_input_dirty: false,
            pending_prompt_typeahead: false,
            idle_background_output: None,
            agent_prompt_generation: 0,
            armed_agent_execution: None,
            active_agent_execution: None,
            current_command_text: None,
            current_command_exact: false,
            colors: DynamicColorState::default(),
            theme_default_colors: DefaultColors::FALLBACK,
            theme_ansi_colors: None,
            osc_reply_terminator: OSC_ST,
            codex_state: None,
            pending_notifications: Vec::new(),
            pending_completed_commands: std::collections::VecDeque::new(),
            current_command_id: None,
            current_command_start_id: None,
            current_command_start_lifecycle: None,
            shell_marker_clock: ShellMarkerClock::default(),
            output_stream: None,
            running_output_source: None,
            current_output_head_dropped: false,
            pending_zone_row_trim: 0,
            consumed_execution_ids: VecDeque::new(),
            current_command_started_at: None,
            current_command_cwd: None,
            current_command_truncated: false,
            captured_output_bytes: 0,
            cleared_blocks: None,
        }
    }

    fn decode_base64(value: &str) -> Option<String> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(value)
            .ok()?;
        String::from_utf8(bytes).ok()
    }

    #[cfg(test)]
    fn osc52_clipboard_text_is_unsafe(text: &str) -> bool {
        text.chars().any(|character| {
            if matches!(character, '\n' | '\t' | '\r') {
                false
            } else {
                character.is_control()
                    || character == '\u{fffd}'
                    || jterm_core::review_input::is_visual_spoofing_character(character)
            }
        })
    }

    pub fn foreground_override(&self) -> Option<(u8, u8, u8)> {
        self.colors.foreground_override()
    }

    pub fn background_override(&self) -> Option<(u8, u8, u8)> {
        self.colors.background_override()
    }

    pub fn cursor_override(&self) -> Option<(u8, u8, u8)> {
        self.colors.cursor_override()
    }

    pub fn palette_overrides(&self) -> &DynamicColorPalette {
        self.colors.palette_overrides()
    }

    /// Adopt the host theme's default colours. Called when a session is
    /// created and whenever the theme changes, so OSC 10/11/12 queries and the
    /// `CSI ? 996 n` colour-scheme report describe what is actually on screen.
    /// Explicit OSC 10/11/12 sets are kept apart and still win.
    pub fn set_default_colors(&mut self, fg: (u8, u8, u8), bg: (u8, u8, u8), cursor: (u8, u8, u8)) {
        let was_dark = self.default_background_is_dark();
        self.theme_default_colors = DefaultColors { fg, bg, cursor };
        // Mode 2031 subscribers (Claude Code, neovim) learn about a dark/light
        // flip unprompted, with the same report DSR 996 answers. The caller
        // flushes it: nothing else drains the buffer while the PTY is quiet.
        let is_dark = self.default_background_is_dark();
        if self.vt.protocol.modes().contains(&2031) && is_dark != was_dark {
            let report: &[u8] = if is_dark {
                b"\x1b[?997;1n"
            } else {
                b"\x1b[?997;2n"
            };
            self.output_buffer.extend_from_slice(report);
        }
    }

    /// Adopt the host theme's 16 ANSI colours for OSC 4 queries.
    pub fn set_ansi_colors(&mut self, colors: [(u8, u8, u8); 16]) {
        self.theme_ansi_colors = Some(colors);
    }

    /// Effective default background: an OSC 11 set, else the theme's.
    fn effective_default_bg(&self) -> (u8, u8, u8) {
        self.colors
            .dynamic_bg
            .unwrap_or(self.theme_default_colors.bg)
    }

    /// Whether the effective default background reads as dark, judged by its
    /// relative luminance (ITU-R BT.709 weights) against the midpoint.
    fn default_background_is_dark(&self) -> bool {
        let (r, g, b) = self.effective_default_bg();
        let luma = 0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b);
        luma < 128.0
    }

    fn append_osc_5522_status(&mut self, metadata: &str, payload: Option<&str>) {
        jterm_engine::osc::append_clipboard_status(
            &mut self.output_buffer,
            self.osc_reply_terminator,
            metadata,
            payload,
        );
    }

    fn handle_osc_color(&mut self, command: &str, value: &str) {
        use jterm_engine::colors::TerminalDefaultColors;
        use jterm_engine::semantics::Effect;

        let defaults = TerminalDefaultColors {
            foreground: self.theme_default_colors.fg,
            background: self.theme_default_colors.bg,
            cursor: self.theme_default_colors.cursor,
            ansi: self
                .theme_ansi_colors
                .unwrap_or_else(|| TerminalDefaultColors::default().ansi),
        };
        for effect in
            self.colors
                .apply_frost_osc(command, value, self.osc_reply_terminator, defaults)
        {
            if let Effect::Reply(bytes) = effect {
                self.output_buffer.extend(bytes);
            }
        }
    }

    fn handle_osc8(&mut self, value: &str) {
        self.osc8.apply_osc8(
            &mut self.vt.screen,
            value,
            crate::link::is_openable_url,
            jterm_core::review_input::contains_visual_spoofing,
        );
    }

    /// Materialize OSC 8 cell metadata into visible link spans. Every target
    /// passes the opener policy again here so stale/corrupt keys fail closed;
    /// `open_link` performs the final check at activation time as well.
    pub fn osc8_links_in_visible_cells<'a>(
        &self,
        visible_cells: impl Into<RowView<'a>>,
    ) -> Vec<crate::link::Link> {
        let visible_cells = visible_cells.into();
        let mut links = Vec::new();
        for (line, cells) in visible_cells.iter().enumerate() {
            let mut col = 0;
            while col < cells.len() {
                let key = cells[col].hyperlink_id;
                if key.is_none() {
                    col += 1;
                    continue;
                }
                let col_start = col;
                col += 1;
                while col < cells.len() && cells[col].hyperlink_id == key {
                    col += 1;
                }
                let Some(uri) = self.osc8.resolve(key) else {
                    continue;
                };
                if !crate::link::is_openable_url(uri) {
                    continue;
                }
                links.push(crate::link::Link {
                    group: None,
                    location: None,
                    line,
                    col_start,
                    col_end: col,
                    link_type: crate::link::LinkType::Url,
                    text: uri.to_owned(),
                });
            }
        }
        links
    }

    #[cfg(test)]
    fn osc8_interned_count(&self) -> usize {
        self.osc8.retained_count()
    }

    /// Whether OSC 133 metadata text is unsafe to correlate on or to show.
    ///
    /// Control characters were the only thing this used to refuse, so a cwd or
    /// execution id spelled with a zero-width joiner, a bidi override or an
    /// interlinear annotation control reached the block menu, the Markdown
    /// export and the agent prompt rendered raw — text that draws as one thing
    /// and means another, chosen entirely by whatever wrote to the PTY. The
    /// shared rule is `jterm_core`'s, and the terminal-specific variant is the
    /// one that matters here because U+FFF9..=U+FFFB render as nothing in this
    /// family's grids.
    fn osc_metadata_is_ambiguous(text: &str) -> bool {
        text.chars().any(|character| {
            character == '\u{fffd}'
                || character.is_control()
                || jterm_core::review_input::is_terminal_visual_spoofing_character(character)
        })
    }

    fn decode_osc_metadata(value: &str, max_bytes: usize) -> Option<String> {
        if value.len() > max_bytes.saturating_mul(3) {
            return None;
        }
        let bytes = value.as_bytes();
        let mut decoded = Vec::with_capacity(bytes.len().min(max_bytes));
        let mut index = 0;
        while index < bytes.len() {
            if decoded.len() >= max_bytes {
                return None;
            }
            if bytes[index] == b'%' {
                let high = *bytes.get(index + 1)?;
                let low = *bytes.get(index + 2)?;
                let nibble = |byte: u8| match byte {
                    b'0'..=b'9' => Some(byte - b'0'),
                    b'a'..=b'f' => Some(byte - b'a' + 10),
                    b'A'..=b'F' => Some(byte - b'A' + 10),
                    _ => None,
                };
                decoded.push((nibble(high)? << 4) | nibble(low)?);
                index += 3;
            } else {
                decoded.push(bytes[index]);
                index += 1;
            }
        }
        String::from_utf8(decoded).ok()
    }

    /// Percent-decode command metadata into a UTF-8-safe bounded prefix.
    /// Parsing stops once the retained prefix is full, so a large OSC cannot
    /// force a second unbounded allocation. Malformed/control-bearing retained
    /// text is rejected and the visible prompt capture remains the fallback.
    fn decode_osc_command_metadata(value: &str) -> Option<CommandCapture> {
        let bytes = value.as_bytes();
        let mut decoded = Vec::with_capacity(bytes.len().min(MAX_CAPTURED_COMMAND_BYTES));
        let mut index = 0usize;
        let mut truncated = false;
        while index < bytes.len() {
            if decoded.len() >= MAX_CAPTURED_COMMAND_BYTES {
                truncated = true;
                break;
            }
            if bytes[index] == b'%' {
                let high = *bytes.get(index + 1)?;
                let low = *bytes.get(index + 2)?;
                let nibble = |byte: u8| match byte {
                    b'0'..=b'9' => Some(byte - b'0'),
                    b'a'..=b'f' => Some(byte - b'a' + 10),
                    b'A'..=b'F' => Some(byte - b'A' + 10),
                    _ => None,
                };
                decoded.push((nibble(high)? << 4) | nibble(low)?);
                index += 3;
            } else {
                decoded.push(bytes[index]);
                index += 1;
            }
        }
        truncated |= index < bytes.len();

        let valid_len = match std::str::from_utf8(&decoded) {
            Ok(_) => decoded.len(),
            Err(error) if truncated && error.error_len().is_none() => error.valid_up_to(),
            Err(_) => return None,
        };
        decoded.truncate(valid_len);
        let text = String::from_utf8(decoded).ok()?;
        if Self::osc_metadata_is_ambiguous(&text) {
            return None;
        }
        Some(CommandCapture { text, truncated })
    }

    /// Exact visible command input after OSC 133 `B`, excluding the prompt.
    fn current_prompt_command_capture(&self) -> Option<CommandCapture> {
        let ZoneState::CommandStarted(_, start_row) = self.current_zone_state else {
            return None;
        };
        let start_col = self.current_command_start_col?;
        let last_row = self
            .current_command_extent_row
            .unwrap_or(start_row)
            .max(start_row);
        let total_rows = self.scrollback.len() + self.vt.screen.grid.rows();
        if start_row >= total_rows {
            return None;
        }
        let last_row = last_row.min(total_rows.saturating_sub(1));
        let mut capture = CommandCapture::default();

        for absolute_row in start_row..=last_row {
            let append_cells = |capture: &mut CommandCapture,
                                cells: &[TerminalCell],
                                wrapped: bool| {
                let first_col = if absolute_row == start_row {
                    start_col.min(cells.len())
                } else {
                    0
                };
                let cells = &cells[first_col..];
                let end = if wrapped {
                    cells.len()
                } else {
                    cells
                        .iter()
                        .rposition(|cell| !cell.flags.wide_continuation() && cell.character != ' ')
                        .map_or(0, |index| index + 1)
                };
                for cell in &cells[..end] {
                    if !cell.flags.wide_continuation() && !capture.push_char(cell.character) {
                        return false;
                    }
                }
                true
            };

            let (appended, wrapped) = if absolute_row < self.scrollback.len() {
                let line = &self.scrollback[absolute_row];
                let cells = decompress_history_row(line);
                (
                    append_cells(&mut capture, &cells, line.is_wrapped),
                    line.is_wrapped,
                )
            } else {
                let grid_row = absolute_row - self.scrollback.len();
                let wrapped = self.vt.screen.grid.row_wrapped[grid_row];
                (
                    append_cells(&mut capture, &self.vt.screen.grid[grid_row], wrapped),
                    wrapped,
                )
            };
            if !appended {
                return Some(capture.ensure_command_identity());
            }
            if !wrapped && absolute_row < last_row && !capture.push_char('\n') {
                return Some(capture.ensure_command_identity());
            }
        }
        Some(capture)
    }

    /// Existing terminal observations only; no new input ledger or protocol state.
    /// Check cheap dirty/pending facts before the existing bounded prompt capture.
    pub(crate) fn live_activity_facts(&self) -> crate::organism_activity::ActivityFacts {
        self.activity_facts()
            .with_prompt_ready(|| self.agent_prompt_status().is_ready())
    }

    /// Close admission asks whether work has returned to a clean semantic
    /// prompt. A right prompt (for example jsh's elapsed duration) is terminal
    /// decoration, not accepted user input or a running builtin. Agent approval
    /// deliberately retains its stricter whole-input capture above.
    pub(crate) fn window_close_prompt_ready(&self) -> bool {
        !self.vt.screen.use_alt_buffer
            && self
                .activity_facts()
                .with_prompt_ready(|| {
                    matches!(self.current_zone_state, ZoneState::CommandStarted(_, _))
                })
                .prompt_ready
    }

    fn activity_facts(&self) -> crate::organism_activity::ActivityFacts {
        crate::organism_activity::ActivityFacts {
            running: self.is_command_running(),
            prompt_ready: false,
            input_tainted: self.agent_prompt_input_tainted,
            input_dirty: self.idle_prompt_input_dirty,
            submission_pending: self.prompt_submission_pending,
            cancel_pending: self.prompt_cancel_pending,
            typeahead_pending: self.pending_prompt_typeahead,
            agent_armed: self.armed_agent_execution.is_some(),
            agent_active: self.active_agent_execution.is_some(),
        }
    }

    pub fn agent_prompt_status(&self) -> AgentPromptStatus {
        match self.current_zone_state {
            ZoneState::CommandStarted(_, _) => {
                if self.agent_prompt_input_tainted
                    || self
                        .current_prompt_command_capture()
                        .is_none_or(|capture| !capture.text.is_empty())
                {
                    AgentPromptStatus::InputNotEmpty
                } else {
                    AgentPromptStatus::Ready
                }
            }
            ZoneState::OutputStarted(_, _, _) => AgentPromptStatus::Busy,
            ZoneState::Idle | ZoneState::PromptStarted(_) => {
                AgentPromptStatus::ShellIntegrationUnavailable
            }
        }
    }

    /// Record accepted local input before its echo can return from the PTY.
    /// Clearing/editing that line does not re-authorize Agent: a new OSC 133
    /// prompt is the unambiguous reset boundary.
    pub fn note_user_input(&mut self, input: &[u8]) {
        if input.is_empty() {
            return;
        }
        if matches!(self.current_zone_state, ZoneState::CommandStarted(_, _)) {
            if ((self.prompt_submission_pending || self.prompt_cancel_pending)
                && has_effective_typeahead(input))
                || has_input_after_submission(input)
            {
                self.pending_prompt_typeahead = true;
            }
            if let Some(interrupt) = input.iter().position(|byte| *byte == 0x03) {
                if has_effective_typeahead(&input[interrupt + 1..]) {
                    self.pending_prompt_typeahead = true;
                }
                self.prompt_cancel_pending = true;
            }
            self.prompt_submission_pending |=
                input.iter().any(|byte| matches!(byte, b'\r' | b'\n'));
            self.agent_prompt_input_tainted = true;
            self.idle_prompt_input_dirty = true;
        } else if has_effective_typeahead(input) {
            // Input sent to a running command may be readline typeahead. Do
            // not let the next B immediately classify its delayed echo as
            // asynchronous output or authorize an Agent replacement.
            self.pending_prompt_typeahead = true;
        }
    }

    /// Record a terminal-generated protocol reply once it has been admitted
    /// to the PTY write queue. A shell/readline can echo or otherwise consume
    /// these bytes just like typeahead, so they must never authorize Agent or
    /// seed a commandless Background block.
    pub(crate) fn note_protocol_response(&mut self) {
        if matches!(self.current_zone_state, ZoneState::CommandStarted(_, _)) {
            if self.prompt_submission_pending || self.prompt_cancel_pending {
                self.pending_prompt_typeahead = true;
            }
            self.agent_prompt_input_tainted = true;
            self.idle_prompt_input_dirty = true;
        } else {
            self.pending_prompt_typeahead = true;
        }
    }

    pub fn arm_agent_execution(
        &mut self,
        generation: u64,
        command: &str,
    ) -> Result<(), AgentPromptStatus> {
        if crate::review_text::validate_single_line(
            command,
            crate::review_text::MAX_AGENT_COMMAND_BYTES,
        )
        .is_err()
        {
            return Err(AgentPromptStatus::UnsafeCommand);
        }
        let status = self.agent_prompt_status();
        if !status.is_ready() || self.armed_agent_execution.is_some() {
            return Err(if status.is_ready() {
                AgentPromptStatus::Busy
            } else {
                status
            });
        }
        self.armed_agent_execution = Some(ArmedAgentExecution {
            generation,
            prompt_generation: self.agent_prompt_generation,
            command: command.to_string(),
        });
        // Approved Agent payloads submit the line outside bracketed-paste
        // framing. Until C confirms execution, any ordinary write admitted
        // afterward may survive as typeahead for the next prompt.
        self.prompt_submission_pending = true;
        self.idle_prompt_input_dirty = true;
        Ok(())
    }

    pub fn disarm_agent_execution(&mut self, generation: u64) {
        if self
            .armed_agent_execution
            .as_ref()
            .is_some_and(|armed| armed.generation == generation)
        {
            self.armed_agent_execution = None;
            self.prompt_submission_pending = false;
        }
    }

    fn mark_command_echo_extent(&mut self, write_col: usize, write_col_end: usize) {
        native_retraction::echo(self, write_col, write_col_end);
    }

    /// Record a direct printable-cell write while the shell is resting after
    /// OSC 133 `B`. Control-only redraws never call this hook, whitespace can
    /// update an existing candidate but cannot start one, and alt-screen bytes
    /// are deliberately excluded.
    fn note_idle_background_cells(&mut self, col: usize, col_end: usize, has_visible_text: bool) {
        native_retraction::idle(self, col, col_end, has_visible_text);
    }

    fn idle_background_capture_active(&self) -> bool {
        !self.vt.screen.use_alt_buffer
            && !self.idle_prompt_input_dirty
            && matches!(self.current_zone_state, ZoneState::CommandStarted(_, _))
            && self.idle_background_output.is_some()
    }

    fn append_idle_background_bytes(&mut self, input: &[u8]) {
        if let Some(pending) = self.idle_background_output.as_mut() {
            pending.append(input, Self::IDLE_BACKGROUND_CAPTURE_BYTES);
        }
    }

    fn execution_id_was_consumed(&self, id: &str) -> bool {
        self.consumed_execution_ids
            .iter()
            .any(|consumed| consumed == id)
    }

    fn remember_consumed_execution_id(&mut self, id: Option<&str>) {
        let Some(id) = id.filter(|id| !id.is_empty()) else {
            return;
        };
        if self.execution_id_was_consumed(id) {
            return;
        }
        if self.consumed_execution_ids.len() >= MAX_CONSUMED_EXECUTION_IDS {
            self.consumed_execution_ids.pop_front();
        }
        self.consumed_execution_ids.push_back(id.to_string());
    }

    fn display_inline_media(&mut self, file: &[u8]) -> Option<()> {
        let screen = &self.vt.screen;
        let col = screen.cursor_col;
        let viewport = (screen.grid.row_len(), screen.grid.rows());
        let width = self.viewport_pixel_width / viewport.0 as u32;
        let height = self.viewport_pixel_height / viewport.1 as u32;
        let cell = (
            width.clamp(1, u16::MAX.into()) as u16,
            height.clamp(1, u16::MAX.into()) as u16,
        );
        let media =
            self.kitty_graphics
                .decode_media(file, cell, viewport, col, !screen.pending_wrap)?;
        let rows = usize::from(media.rows);
        let cols = usize::from(media.cols);
        // Anchor after any bottom-margin scroll so the placement has the
        // same lifetime and row identity as the text it accompanies.
        if screen.cursor_row > screen.scroll_region_bottom {
            if screen.cursor_row + rows > viewport.1 {
                return None;
            }
        } else if rows
            > screen.scroll_region_bottom + 1 - screen.cursor_row.min(screen.scroll_region_top)
        {
            return None;
        }
        for _ in 1..rows {
            self.move_vertical(VerticalMotion::LineFeed);
        }
        let row = (self.vt.screen.cursor_row + 1).checked_sub(rows)?;
        let screen = &self.vt.screen;
        self.kitty_graphics.place_media(
            media,
            PlacementPosition {
                col: col as u32,
                row: row as u32,
                buffer_row: self.scrollback.len().saturating_add(row),
                alternate_rows: screen.use_alt_buffer.then(|| &screen.grid.row_ids()[row..]),
            },
        );
        self.note_chat_native_takeover();
        self.vt.screen.cursor_col = (col + cols).min(viewport.0 - 1);
        Some(())
    }

    fn handle_osc_payload(
        &mut self,
        payload: &[u8],
        bel_terminated: bool,
        packet_end: Option<u64>,
    ) {
        use jterm_engine::osc::{NativeOsc, NativeOscProfile, OscPacket};

        if let Some(file) = payload.strip_prefix(b"1337;File=") {
            self.display_inline_media(file);
            return;
        }
        let Some(event) = OscPacket::decode(payload, bel_terminated).native_event(
            NativeOscProfile::Frost,
            &mut self.osc_reply_terminator,
            &mut self.shell_marker_clock,
            packet_end,
        ) else {
            return;
        };
        match event {
            NativeOsc::Title(command, value) => {
                if let Some(title) = Self::accepted_title(value) {
                    self.titles.set_osc(command, &title);
                }
            }
            NativeOsc::Directory(value) => {
                // A rejected report cannot replace the last known local cwd.
                let accepted = Self::decode_osc7_cwd(value);
                let idle_cwd = accepted.as_deref().filter(|_| {
                    !self.vt.screen.use_alt_buffer
                        && !self.is_command_running()
                        && !self.prompt_submission_pending
                });
                self.observe_organism_idle_cwd(idle_cwd);
                if let Some(cwd) = accepted {
                    self.current_working_dir = Some(cwd);
                }
            }
            NativeOsc::Hyperlink(value) => self.handle_osc8(value),
            NativeOsc::Color(command, value) => self.handle_osc_color(command, value),
            NativeOsc::Notification(notification) => notification.enqueue(
                &mut self.pending_notifications,
                || jterm_core::identity::get().app_name.to_owned(),
                jterm_core::review_input::is_terminal_visual_spoofing_character,
            ),
            NativeOsc::ShellMarker(value, position) => self.handle_osc_133(value, position),
            NativeOsc::Clipboard(value) => self.handle_osc_52(value),
            NativeOsc::ClipboardExtension(metadata, value) => self.handle_osc_5522(metadata, value),
            NativeOsc::CodexState(state) => {
                if self.is_alt_buffer_active() {
                    self.codex_state = Some(state);
                }
            }
            NativeOsc::JshSession(_) => {}
        }
    }

    fn handle_osc_133(&mut self, value: &str, position: Option<ShellMarkerPosition>) {
        use jterm_core::execution_journal::{
            is_valid_jsh_cwd, is_valid_jsh_execution_id, is_valid_jsh_session_id,
        };
        use jterm_core::parser::{
            MAX_OSC133_CWD_BYTES, MAX_OSC133_ID_BYTES, MAX_OSC133_SESSION_ID_BYTES,
        };

        // Every mark reasons about absolute rows, and `D` reads and rewrites
        // the retained zones, so the deferred trim is settled at the one point
        // inside an ingest batch where zone geometry is consulted.
        self.settle_zone_row_trim();
        // OSC 133 while the alternate screen is active is dropped entirely
        // (ember's rule): `absolute_row` would be computed against the alt
        // grid's cursor, and any zone it produced would corrupt the
        // primary-screen history. A command that flips to the alt screen
        // mid-lifecycle (vim) keeps its pending [`ZoneState`] and finalizes
        // normally when its `D` arrives back on the primary screen.
        if self.vt.screen.use_alt_buffer {
            return;
        }
        let absolute_row = self.scrollback.len() + self.vt.screen.cursor_row;
        let mut parts = value.split(';');
        let mark = match parts.next() {
            Some("A") => 'A',
            Some("B") => 'B',
            Some("C") => 'C',
            Some("D") => 'D',
            _ => return,
        };
        let mut mark_id = None;
        let mut mark_id_present = false;
        let mut metadata_command: Option<CommandCapture> = None;
        let mut metadata_cwd = None;
        let mut metadata_duration_ms = None;
        let mut metadata_truncated = false;
        // `session_id`, `seq` and `started_at_ms` name the exact journal Start
        // generation this execution belongs to, and jsh emits all three on `C`
        // and only on `C` — its `D` packet carries the id, a duration and the
        // directory the command ENDED in, nothing more. Reading them off any
        // other mark would let a late, replayed or forged completion assemble
        // an identity for a Start this terminal never observed, so the slots
        // are gated on the mark rather than merged across the lifecycle.
        let start_identity = mark == 'C';
        let mut metadata_session_id: Option<String> = None;
        let mut metadata_seq: Option<u64> = None;
        let mut metadata_started_at_ms: Option<u64> = None;
        // jsh correlation metadata rides on C/D as percent-encoded key/value
        // params. Parse it per mark instead of leaving an id in global state
        // where an unrelated later D could inherit it.
        //
        // Aliases name one semantic slot, so a repeat is ambiguity, not an
        // update. Last-wins let PTY output retract a truncation disclosure
        // with a second `cmd_truncated=0`, or choose which of two
        // contradictory cwds a finished block is labelled with. Core's parser
        // fails closed on a repeated slot and so does this one.
        let mut seen_id = false;
        let mut seen_session_id = false;
        let mut seen_seq = false;
        let mut seen_started_at_ms = false;
        let mut seen_command = false;
        let mut seen_cwd = false;
        let mut seen_duration = false;
        let mut seen_truncated = false;
        for part in parts {
            let Some((key, raw)) = part.split_once('=') else {
                continue;
            };
            match key {
                "id" | "jsh_id" | "execution_id" | "command_id" => {
                    mark_id_present = true;
                    if std::mem::replace(&mut seen_id, true) {
                        mark_id = None;
                        continue;
                    }
                    // The wire cap, not the journal's. `parser` deliberately
                    // keeps these apart: `id=` is an opaque correlation token a
                    // producer other than jsh may make longer, and jsh's
                    // narrower 192-byte grammar is applied where it belongs —
                    // at the journal envelope below, via
                    // `is_valid_jsh_execution_id`. Decoding the wire field with
                    // the journal's cap made frost reject an id of 193..=1024
                    // bytes that core, anvil, forge and ember all accept, and a
                    // `D` carrying one is treated as forged: the zone is
                    // finalized stale at the next prompt with no exit code,
                    // duration or D-side metadata.
                    mark_id = Self::decode_osc_metadata(raw, MAX_OSC133_ID_BYTES)
                        .filter(|id| !id.is_empty() && !Self::osc_metadata_is_ambiguous(id));
                }
                "session_id" => {
                    if !start_identity {
                        continue;
                    }
                    if std::mem::replace(&mut seen_session_id, true) {
                        metadata_session_id = None;
                        continue;
                    }
                    metadata_session_id =
                        Self::decode_osc_metadata(raw, MAX_OSC133_SESSION_ID_BYTES)
                            .filter(|id| is_valid_jsh_session_id(id));
                }
                "seq" => {
                    if !start_identity {
                        continue;
                    }
                    if std::mem::replace(&mut seen_seq, true) {
                        metadata_seq = None;
                        continue;
                    }
                    // Deliberately not trimmed, so this accepts exactly the
                    // spellings core's parser does; the value is later matched
                    // against jsh's own on-disk Start.
                    metadata_seq = raw.parse::<u64>().ok();
                }
                "started_at_ms" => {
                    if !start_identity {
                        continue;
                    }
                    if std::mem::replace(&mut seen_started_at_ms, true) {
                        metadata_started_at_ms = None;
                        continue;
                    }
                    metadata_started_at_ms = raw.parse::<u64>().ok();
                }
                // All four spellings name the command line, and all four are
                // percent-encoded: the bare `command=` used to be taken
                // verbatim here, so a path or argument containing `%20` was
                // recorded with the escape still in it while `cmdline_url`
                // carrying the same text decoded correctly.
                "cmdline_url" | "command_url" | "command" | "cmdline" => {
                    if std::mem::replace(&mut seen_command, true) {
                        metadata_command = None;
                        continue;
                    }
                    metadata_command = Self::decode_osc_command_metadata(raw);
                }
                "cwd" | "cwd_url" => {
                    if std::mem::replace(&mut seen_cwd, true) {
                        metadata_cwd = None;
                        continue;
                    }
                    // Both spellings are percent-decoded, so a literal `%`
                    // in a plain `cwd` path is mangled. Family-consistent:
                    // ember decodes the bare key the same way, and shells
                    // that send `cwd` unencoded with a literal `%` are the
                    // ones off-contract.
                    metadata_cwd =
                        Self::decode_osc_metadata(raw, MAX_OSC133_CWD_BYTES).filter(|cwd| {
                            is_valid_jsh_cwd(cwd) && !Self::osc_metadata_is_ambiguous(cwd)
                        });
                }
                "duration" | "duration_ms" => {
                    if std::mem::replace(&mut seen_duration, true) {
                        metadata_duration_ms = None;
                        continue;
                    }
                    metadata_duration_ms = raw.trim().parse::<u64>().ok();
                }
                "cmd_truncated" | "command_truncated" => {
                    if std::mem::replace(&mut seen_truncated, true) {
                        // Ambiguous disclosure must not turn a known truncated
                        // command back into an apparently complete one.
                        metadata_truncated = true;
                        continue;
                    }
                    metadata_truncated = match raw.trim() {
                        "0" => false,
                        "1" => true,
                        value if value.eq_ignore_ascii_case("false") => false,
                        value if value.eq_ignore_ascii_case("true") => true,
                        // A producer chose to send the disclosure but did not
                        // encode its state. Treat that as inexact, not as the
                        // default `false` that claims a command is complete.
                        _ => true,
                    };
                }
                _ => {}
            }
        }
        match mark {
            'A' => {
                if seen_cwd {
                    self.observe_organism_idle_cwd(metadata_cwd.as_deref());
                } else if self.is_command_running() || self.prompt_submission_pending {
                    // A missing D cannot carry the previous execution's cwd
                    // into a fresh prompt, even when the sticky OSC 7 remains.
                    self.organism_idle_cwd = None;
                }
                self.watch_batch.ended |= self.is_command_running();
                self.watch_batch.boundary = true;
                // A fresh prompt while a command was still mid-output (`C`
                // seen, `D` lost in an alt-screen detour or crashed shell
                // integration) finalizes that zone instead of silently
                // discarding it — otherwise the pending state would paint
                // the accent "running" stripe forever (ember's rule). A
                // pending `PromptStarted`/`CommandStarted` is NOT finalized:
                // that is just an idle prompt being redrawn (ctrl+l, resize)
                // re-emitting its embedded `A`/`B` marks.
                let carry_dirty_edit =
                    matches!(self.current_zone_state, ZoneState::CommandStarted(_, _))
                        && self.idle_prompt_input_dirty
                        && !self.prompt_submission_pending
                        && !self.prompt_cancel_pending;
                if carry_dirty_edit {
                    self.pending_prompt_typeahead = true;
                }
                self.finalize_stale_zone(absolute_row, position);
                self.finalize_idle_background_output();
                self.record_abandoned_armed_agent_command();
                // Prompt start. Any leftover execution timestamp belongs to a
                // command that never reported `D`; drop it so it cannot leak
                // into a later command's duration.
                if let Some(row) = self.raw_row_id_at_absolute(absolute_row) {
                    self.spacing_prompt_rows.retain(|previous| *previous != row);
                    if self.vt.screen.cursor_col == 0 && !self.vt.screen.use_alt_buffer {
                        self.spacing_prompt_rows.push_back(row);
                        while self.spacing_prompt_rows.len() > MAX_COMMAND_ZONES + 1 {
                            self.spacing_prompt_rows.pop_front();
                        }
                    }
                }
                self.current_zone_state = ZoneState::PromptStarted(absolute_row);
                self.chat_native_takeover = false;
                self.current_command_started_at = None;
                self.current_command_start_col = None;
                self.current_command_extent_row = None;
                self.current_output_start_col = None;
                self.current_output_start_row_id = None;
                self.current_output_extent_row = None;
                self.current_output_extent_col = None;
                self.current_output_extent_row_id = None;
                self.current_command_text = None;
                self.current_command_exact = false;
                self.current_command_id = mark_id;
                self.current_command_start_id = None;
                self.current_command_start_lifecycle = None;
                self.current_command_cwd = metadata_cwd;
                self.current_command_truncated = false;
                self.agent_prompt_input_tainted = false;
                self.prompt_submission_pending = false;
                self.prompt_cancel_pending = false;
                self.idle_prompt_input_dirty = false;
                self.armed_agent_execution = None;
                self.active_agent_execution = None;
            }
            'B' => {
                // Command start (user is typing the command)
                if let ZoneState::PromptStarted(prompt_start) = self.current_zone_state {
                    self.current_zone_state = ZoneState::CommandStarted(prompt_start, absolute_row);
                    self.current_command_start_col = Some(self.vt.screen.cursor_col);
                    self.current_command_extent_row = Some(absolute_row);
                    self.current_output_start_col = None;
                    self.current_output_start_row_id = None;
                    self.current_output_extent_row = None;
                    self.current_output_extent_col = None;
                    self.current_output_extent_row_id = None;
                    self.current_command_text = None;
                    self.current_command_exact = false;
                    // A `B` can only follow the `A` that already cleared this,
                    // but keep the two Start slots retired together so a future
                    // prompt-side path cannot leave one of them behind.
                    self.current_command_start_lifecycle = None;
                    if mark_id.is_some() {
                        self.current_command_id.clone_from(&mark_id);
                    }
                    if seen_cwd {
                        self.observe_organism_idle_cwd(metadata_cwd.as_deref());
                        self.current_command_cwd = metadata_cwd;
                    }
                    let typeahead = std::mem::take(&mut self.pending_prompt_typeahead);
                    self.agent_prompt_input_tainted = typeahead;
                    self.idle_prompt_input_dirty = typeahead;
                    self.idle_background_output = Some(IdleBackgroundOutput::new(
                        absolute_row,
                        self.vt.screen.cursor_col,
                        self.vt.screen.grid.row_len(),
                    ));
                    self.prompt_submission_pending = false;
                    self.prompt_cancel_pending = false;
                    self.agent_prompt_generation = self.agent_prompt_generation.wrapping_add(1);
                    self.armed_agent_execution = None;
                    self.active_agent_execution = None;
                }
            }
            'C' => {
                // Command executed (output begins)
                if let ZoneState::CommandStarted(prompt_start, cmd_start) = self.current_zone_state
                {
                    let size = (
                        self.vt.screen.grid.row_len() as u16,
                        self.vt.screen.grid.rows() as u16,
                    );
                    self.running_output_source =
                        position.map(|position| RunningExecutionSource::new(position, size));
                    self.current_output_head_dropped = false;
                    self.organism_idle_cwd = None;
                    // Anything printed while the prompt was idle stays inline
                    // when a command starts before the next A; Anvil/Forge do
                    // not splice it into the command's output block.
                    self.idle_background_output = None;
                    self.prompt_submission_pending = false;
                    self.prompt_cancel_pending = false;
                    let metadata_capture = metadata_command
                        .filter(|capture| capture.truncated || !capture.text.trim().is_empty());
                    // Exact means the shell supplied the command as OSC 133
                    // metadata; prompt-row reconstruction stays inexact even
                    // when it happens to match what ran.
                    let command_exact = metadata_capture.is_some();
                    let capture = metadata_capture
                        .or_else(|| self.current_prompt_command_capture())
                        .unwrap_or_else(CommandCapture::unavailable)
                        .ensure_command_identity();
                    let captured_command = capture.text;
                    self.current_command_truncated |= capture.truncated || metadata_truncated;
                    self.current_command_text = Some(captured_command.clone());
                    self.current_command_exact = command_exact;
                    self.current_output_start_col = Some(self.vt.screen.cursor_col);
                    self.current_output_start_row_id =
                        self.vt.screen.grid.raw_row_id(self.vt.screen.cursor_row);
                    self.current_output_extent_row = None;
                    self.current_output_extent_col = None;
                    self.current_output_extent_row_id = None;
                    self.current_command_start_id.clone_from(&mark_id);
                    // All four slots or nothing. A partial envelope has no
                    // journal meaning, and retaining the pieces would let the
                    // matching `D` — or a forged one — supply the rest.
                    self.current_command_start_lifecycle = match (
                        mark_id
                            .as_deref()
                            .filter(|id| is_valid_jsh_execution_id(id)),
                        metadata_session_id.as_deref(),
                        metadata_seq,
                        metadata_started_at_ms,
                    ) {
                        (Some(id), Some(session_id), Some(seq), Some(started_at_ms)) => {
                            Some(StartLifecycle {
                                id: id.to_owned(),
                                session_id: session_id.to_owned(),
                                seq,
                                started_at_ms,
                            })
                        }
                        _ => None,
                    };
                    if mark_id.is_some() {
                        self.current_command_id.clone_from(&mark_id);
                    }
                    // An explicit but invalid cwd invalidates the earlier
                    // prompt observation; it cannot retain another location.
                    if seen_cwd {
                        self.current_command_cwd = metadata_cwd;
                    }
                    let matching_generation = self
                        .armed_agent_execution
                        .as_ref()
                        .filter(|armed| {
                            !self.agent_prompt_input_tainted
                                && !self.current_command_truncated
                                && armed.prompt_generation == self.agent_prompt_generation
                                && armed.command == captured_command
                        })
                        .map(|armed| armed.generation);
                    if let Some(generation) = matching_generation {
                        self.armed_agent_execution = None;
                        self.active_agent_execution = Some(ActiveAgentExecution {
                            generation,
                            execution_id: mark_id.clone(),
                        });
                    }
                    self.projection_scroll_guard.revoke();
                    self.watch_generation = self.watch_generation.and_then(|n| n.checked_add(1));
                    self.inline_cli_command_scope = self
                        .current_command_text
                        .as_deref()
                        .filter(|command| {
                            std::env::var_os("JTERM_AGENT_SCROLLBACK").as_deref()
                                != Some(std::ffi::OsStr::new("0"))
                                && crate::immersive_command::reading_agent_command(command)
                        })
                        .and_then(|_| {
                            self.watch_generation
                                .map(|generation| (generation, absolute_row))
                        });

                    self.watch_batch.starts = self.watch_batch.starts.saturating_add(1).min(2);
                    self.watch_batch.boundary = true;
                    self.current_zone_state =
                        ZoneState::OutputStarted(prompt_start, cmd_start, absolute_row);
                    self.current_command_started_at = Some(std::time::Instant::now());
                }
            }
            'D' => {
                // D closes only a lifecycle that actually reached C. Some
                // integrations emit D on an empty Enter; accepting it here
                // would mint an empty background card and could steal pending
                // asynchronous output that belongs at the next A boundary.
                let ZoneState::OutputStarted(prompt_start, cmd_start, out_start) =
                    self.current_zone_state
                else {
                    return;
                };
                // Command finished. Exit code arrives positionally (`D;0`) or
                // as an jsh-style `exit=`/`exit_code=` param.
                //
                // Decoded the way core's `parse_osc133_exit_status` does, and
                // for the same two reasons. A second outcome slot is ambiguous
                // even when one of the two values is malformed, so it must
                // report Unknown rather than commit to whichever arrived
                // first — otherwise `D;1;exit=0` renders a failed block green.
                // And a malformed `exit=` OCCUPIES the slot: taking the next
                // field instead let `D;exit=x;1` claim an authoritative status
                // the producer never actually spelled.
                let mut seen_exit = false;
                let mut exit_code = None;
                for field in value.split(';').skip(1) {
                    let candidate = match field.split_once('=') {
                        Some(("exit" | "exit_code" | "exit_status", raw)) => {
                            Some(raw.trim().parse::<i32>().ok())
                        }
                        Some(_) => None,
                        // Unknown bare extension flags are not outcome slots;
                        // a numeric bare field is the portable positional one.
                        None => field.trim().parse::<i32>().ok().map(Some),
                    };
                    let Some(candidate) = candidate else {
                        continue;
                    };
                    if std::mem::replace(&mut seen_exit, true) {
                        exit_code = None;
                        break;
                    }
                    exit_code = candidate;
                }
                let d_mark_id = mark_id.clone();
                // An explicitly empty, malformed, control-bearing, or
                // oversized id is not the same as an omitted id. It cannot
                // authorize fallback to whichever execution happens to be
                // current.
                if mark_id_present && d_mark_id.is_none() {
                    return;
                }
                if d_mark_id
                    .as_deref()
                    .is_some_and(|id| self.execution_id_was_consumed(id))
                {
                    return;
                }
                // Correlate ordinary command lifecycles too, not only Agent
                // executions. Prefer C's execution id; when C omitted one,
                // retain the id already adopted from A/B. A stale/spoofed D
                // must not close the live block or consume ids needed by the
                // later matching completion.
                if let Some(finished) = d_mark_id.as_ref() {
                    let expected = self
                        .current_command_start_id
                        .as_ref()
                        .or(self.current_command_id.as_ref());
                    if expected.is_some_and(|expected| expected != finished) {
                        return;
                    }
                }
                // Once an approved command started with a real jsh execution
                // id, only the D carrying that same id may consume it. A fake
                // or stale D is ignored and cannot steal the approval.
                if let Some(active) = self.active_agent_execution.as_ref() {
                    match active.execution_id.as_ref() {
                        Some(expected) if d_mark_id.as_ref() != Some(expected) => return,
                        // A reviewed command whose C had no id must complete
                        // with the same anonymous D shape. A suddenly supplied
                        // id could be a delayed completion from another run.
                        None if d_mark_id.is_some() => return,
                        _ => {}
                    }
                }
                let started_id = self.current_command_id.take();
                let finished_id = mark_id.or(started_id);
                let consumed_id = finished_id.clone();
                let agent_generation = self
                    .active_agent_execution
                    .take()
                    .map(|active| active.generation);
                // A shell-measured `duration=`/`duration_ms=` param wins over
                // the locally timed `C`→`D` span (family rule: the shell saw
                // the whole execution, the terminal only saw the marks).
                let local_duration_ms = self
                    .current_command_started_at
                    .take()
                    .map(|started| started.elapsed().as_millis() as u64);
                let duration_ms = metadata_duration_ms.or(local_duration_ms);
                let command_truncated = self.current_command_truncated || metadata_truncated;
                // D's `cwd_url` is jsh's cwd AFTER the command ran, so any
                // command that changed directory reports its destination
                // there. Overwriting C's cwd with it labelled every such block
                // with the wrong directory — `cd /tmp` run from
                // /home/u/proj recorded /tmp as "the working directory the
                // command ran in" — and that value reaches the block menu, the
                // Markdown export and the agent prompt. So D may only FILL an
                // empty slot, for a shell that reports cwd on D but not on C;
                // it may never replace one. ember and forge both guard this.
                self.observe_organism_idle_cwd(metadata_cwd.as_deref());
                let command_cwd = self.current_command_cwd.take();
                let cwd = command_cwd
                    .clone()
                    .or(metadata_cwd)
                    .or_else(|| self.control_free_osc7_cwd());
                let output_start_col = self.current_output_start_col.unwrap_or(0);
                let output_end = self.live_output_end_row(absolute_row);
                let provenance = self.bind_live_output_provenance(
                    out_start,
                    output_start_col,
                    absolute_row,
                    self.vt.screen.cursor_col,
                );
                let (captured_output, captured_annotations) =
                    self.capture_zone_output(out_start, output_end, output_start_col);
                let output_source = self.finish_output_source(position, captured_output.as_ref());
                let zone = CommandZone {
                    id: 0, // assigned by push_command_zone
                    prompt_start,
                    command_start: Some(cmd_start),
                    output_start: Some(out_start),
                    output_start_col,
                    output_end: Some(output_end),
                    exit_code,
                    command: self.zone_command_text(),
                    duration_ms,
                    finished_at_ms: Self::wall_clock_ms(),
                    command_truncated,
                    command_exact: self.current_command_exact,
                    cwd,
                    captured_output,
                    captured_annotations,
                    output_source,
                    source_shell_id: finished_id.clone(),
                    captured_output_evicted: false,
                    output_preview: String::new(),
                    start_mark_seen: true,
                    completion_provenance: crate::block_mode::CompletionProvenance::ShellReported,
                    rows_evicted: false,
                };
                self.push_command_zone_with_provenance(zone, provenance);
                // Taken, not built: the identity was fixed at `C`, and the id
                // comparison above already refused any `D` naming a different
                // execution.
                let start_lifecycle = self.current_command_start_lifecycle.take();
                self.record_completed_command(
                    cmd_start,
                    out_start,
                    Some((out_start, output_end, output_start_col)),
                    CompletedCommandMetadata {
                        exit_code,
                        duration_ms,
                        command_cwd,
                        execution_id: finished_id,
                        lifecycle: start_lifecycle,
                        agent_generation,
                        completion_provenance:
                            crate::block_mode::CompletionProvenance::ShellReported,
                    },
                );
                self.watch_batch.boundary = true;
                self.watch_batch.ended = true;
                self.remember_consumed_execution_id(consumed_id.as_deref());
                self.current_zone_state = ZoneState::Idle;
                self.current_command_start_col = None;
                self.current_command_extent_row = None;
                self.current_output_start_col = None;
                self.current_output_start_row_id = None;
                self.current_output_extent_row = None;
                self.current_output_extent_col = None;
                self.current_output_extent_row_id = None;
                self.current_command_text = None;
                self.current_command_exact = false;
                self.current_command_start_id = None;
                self.current_command_start_lifecycle = None;
                self.current_command_cwd = None;
                self.current_command_truncated = false;
                self.agent_prompt_input_tainted = false;
                self.prompt_submission_pending = false;
                self.prompt_cancel_pending = false;
                self.idle_prompt_input_dirty = false;
                self.idle_background_output = None;
            }
            _ => {}
        }
    }

    /// Global cap on the bytes held across all zones'
    /// [`CommandZone::captured_output`] snapshots. When exceeded, the OLDEST
    /// zones lose their snapshot (the zone entry stays); a zone whose rows
    /// are still in scrollback then falls back to live extraction.
    pub const MAX_CAPTURED_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

    /// Byte cap of one zone's extracted output text (shared by the live
    /// extraction and the snapshot taken at finalization).
    const ZONE_OUTPUT_CAP_BYTES: usize = 1 << 20;

    /// Newest raw clean-prompt bytes retained until the next OSC 133 `A`.
    /// This matches Anvil/Forge's independent background-output ring and
    /// prevents resize/scrollback geometry from becoming a data-retention
    /// boundary. The finalized plain snapshot is still capped at 1 MiB.
    const IDLE_BACKGROUND_CAPTURE_BYTES: usize = 8 << 20;

    /// Append a finished zone, assigning its stable id and enforcing both the
    /// 256-entry cap and the captured-snapshot byte budget.
    #[allow(dead_code)] // Test/backward-compatible wrapper; production binds provenance.
    fn push_command_zone(&mut self, zone: CommandZone) {
        self.push_command_zone_with_provenance(zone, None);
    }

    fn push_command_zone_with_provenance(
        &mut self,
        mut zone: CommandZone,
        mut provenance: Option<FinishedOutputProvenance>,
    ) {
        // The incoming zone's anchors are current absolute rows, so the
        // retained ones have to be in that same space before it joins them.
        self.settle_zone_row_trim();
        let Some(next_zone_id) = self.next_zone_id.checked_add(1) else {
            // Stable ids are UI capabilities. Once the u64 space is exhausted,
            // seal block history instead of reusing an id that a stale menu,
            // selection, or bookmark could still hold.
            log::error!("OSC 133 block id space exhausted; dropping finalized block");
            return;
        };
        // A capped snapshot contains a prefix, not the final output row.
        // Keep it for copy/search, but never mislabel its end as a tail preview.
        zone.output_preview = zone
            .captured_output
            .as_ref()
            .filter(|(_, capped)| !capped)
            .map_or_else(String::new, |(text, _)| {
                crate::fold_preview::from_plain(text)
            });
        zone.id = self.next_zone_id;
        self.next_zone_id = next_zone_id;
        if let Some(provenance) = provenance.as_mut() {
            provenance.range.zone_id = zone.id;
            self.register_finished_output_provenance(zone.id, provenance.clone());
        }
        self.captured_output_bytes = self
            .captured_output_bytes
            .saturating_add(zone.captured_bytes());
        let mut archive_changed = zone.output_source.is_some();
        self.command_zones.push_back(zone);
        if self.command_zones.len() > MAX_COMMAND_ZONES {
            if let Some(evicted) = self.command_zones.pop_front() {
                archive_changed |= evicted.output_source.is_some();
                self.unregister_finished_output_provenance(evicted.id);
                self.captured_output_bytes = self
                    .captured_output_bytes
                    .saturating_sub(evicted.captured_bytes());
            }
        }
        self.enforce_captured_output_budget(Self::MAX_CAPTURED_OUTPUT_BYTES);
        if archive_changed {
            self.mark_completed_history_changed();
        }
    }

    /// Drop the OLDEST zones' snapshots (never the entries themselves) until
    /// the total fits `budget`. The newest zone's snapshot is exempt: one
    /// snapshot is at most [`Self::ZONE_OUTPUT_CAP_BYTES`], well under the
    /// real budget, so evicting older ones always suffices — the exemption
    /// only matters for the tiny budgets tests drive this with.
    fn enforce_captured_output_budget(&mut self, budget: usize) {
        let newest = self.command_zones.back().map(|zone| zone.id);
        while self.captured_output_bytes > budget {
            let Some(zone) = self
                .command_zones
                .iter_mut()
                .find(|zone| zone.captured_output.is_some() && Some(zone.id) != newest)
            else {
                break;
            };
            let source_changed = zone.output_source.is_some();
            self.captured_output_bytes = self
                .captured_output_bytes
                .saturating_sub(zone.retire_capture());
            if source_changed {
                self.mark_completed_history_changed();
            }
        }
    }

    /// End-exclusive output row at a `D`/next-`A` boundary. If output wrote on
    /// the boundary row, include it even though the cursor never advanced to a
    /// following row (the common `printf foo` without a trailing newline).
    fn live_output_end_row(&self, boundary_row: usize) -> usize {
        let total_rows = self
            .scrollback
            .len()
            .saturating_add(self.vt.screen.grid.rows());
        self.current_output_extent_row
            .map(|row| row.saturating_add(1))
            .unwrap_or(boundary_row)
            .max(boundary_row)
            .min(total_rows)
    }

    fn invalidate_provenance_projection(&mut self) {
        native_retraction::bump(self);
        self.projection_plan_cache = None;
        self.projected_viewport_cache = None;
        self.visible_cells_cache = None;
    }

    fn register_finished_output_provenance(
        &mut self,
        zone_id: u64,
        provenance: FinishedOutputProvenance,
    ) {
        self.unregister_finished_output_provenance(zone_id);
        let last = provenance.row_ids.len().saturating_sub(1);
        for (index, &row_id) in provenance.row_ids.iter().enumerate() {
            let start = if index == 0 {
                provenance.range.start.col
            } else {
                0
            };
            let end = if index == last {
                provenance.range.end.col
            } else {
                usize::MAX
            };
            if row_id.is_tracked() && start < end {
                self.finished_output_owners
                    .entry(row_id)
                    .or_default()
                    .push(FinishedOutputOwner {
                        zone_id,
                        start,
                        end,
                    });
            }
        }
        self.finished_output_provenance.insert(zone_id, provenance);
        self.invalidate_provenance_projection();
    }

    fn unregister_finished_output_provenance(&mut self, zone_id: u64) {
        if native_retraction::unregister_zone(self, zone_id) {
            self.invalidate_provenance_projection();
        }
    }

    fn invalidate_finished_output_span(&mut self, row_id: RawRowId, start: usize, end: usize) {
        if start >= end {
            return;
        }
        let zones: Vec<_> = self
            .finished_output_owners
            .get(&row_id)
            .into_iter()
            .flatten()
            .filter(|owner| start < owner.end && owner.start < end)
            .map(|owner| owner.zone_id)
            .collect();
        for zone_id in zones {
            self.unregister_finished_output_provenance(zone_id);
        }
    }

    fn apply_content_mutation(&mut self, mutation: jterm_engine::screen::RowMutation) {
        if !self.vt.screen.use_alt_buffer && !self.finished_output_owners.is_empty() {
            self.invalidate_finished_output_span(
                mutation.row_id,
                mutation.changed.start,
                mutation.changed.end,
            );
        }
        self.mark_row_dirty(mutation.row);
    }

    fn invalidate_live_output_provenance(&mut self) {
        if self.vt.screen.use_alt_buffer || self.finished_output_owners.is_empty() {
            return;
        }
        let rows: Vec<_> = self.vt.screen.grid.row_ids().to_vec();
        for row_id in rows {
            self.invalidate_finished_output_span(row_id, 0, usize::MAX);
        }
    }

    fn bind_finished_output_provenance(
        &self,
        start_row: usize,
        start_col: usize,
        end_row: usize,
        end_col: usize,
    ) -> Option<FinishedOutputProvenance> {
        let total_rows = self
            .scrollback
            .len()
            .checked_add(self.vt.screen.grid.rows())?;
        if start_row >= total_rows || end_row >= total_rows || start_row > end_row {
            return None;
        }
        let (start_id, start_width) = self.retained_raw_row(start_row)?;
        let (end_id, end_width) = self.retained_raw_row(end_row)?;
        if !start_id.is_tracked() || !end_id.is_tracked() {
            return None;
        }

        let mut start_col = start_col.min(start_width);
        if start_col > 0
            && start_col < start_width
            && self.retained_cell_is_wide_continuation(start_row, start_col)?
        {
            start_col -= 1;
        }
        let mut end_col = end_col.min(end_width);
        if end_col < end_width {
            let end_cell = if let Some(line) = self.scrollback.get(end_row) {
                decompress_history_row(line).get(end_col).copied()
            } else {
                let grid_row = end_row.checked_sub(self.scrollback.len())?;
                (end_col < self.vt.screen.grid.row_len())
                    .then(|| *self.vt.screen.grid.get(grid_row, end_col))
            }?;
            if end_cell.flags.wide_continuation() {
                end_col = end_col.saturating_add(1).min(end_width);
            }
        }
        if start_row == end_row && start_col >= end_col {
            return None;
        }

        let row_ids: Vec<_> = (start_row..=end_row)
            .map(|absolute_row| self.retained_raw_row(absolute_row).map(|row| row.0))
            .collect::<Option<_>>()?;
        if row_ids.iter().any(|row| !row.is_tracked()) {
            return None;
        }
        Some(FinishedOutputProvenance {
            range: FinishedOutputRange {
                zone_id: 0,
                start: RawCellBoundary {
                    row: start_id,
                    col: start_col,
                },
                end: RawCellBoundary {
                    row: end_id,
                    col: end_col,
                },
            },
            row_ids,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn bind_output_provenance(
        &self,
        start_row: usize,
        start_row_id: RawRowId,
        start_col: usize,
        extent_row: usize,
        extent_row_id: RawRowId,
        extent_col: usize,
        boundary_row: usize,
        boundary_col: usize,
        pending_wrap: bool,
    ) -> Option<FinishedOutputProvenance> {
        if self.retained_raw_row(start_row)?.0 != start_row_id
            || self.retained_raw_row(extent_row)?.0 != extent_row_id
        {
            return None;
        }
        let (end_row, end_col) = if boundary_row > extent_row {
            let end_row = boundary_row.checked_sub(1)?;
            (end_row, self.retained_raw_row(end_row)?.1)
        } else if boundary_row == extent_row {
            if pending_wrap {
                (extent_row, self.retained_raw_row(extent_row)?.1)
            } else if boundary_col < extent_col {
                return None;
            } else {
                (extent_row, boundary_col)
            }
        } else {
            return None;
        };
        self.bind_finished_output_provenance(start_row, start_col, end_row, end_col)
    }

    fn bind_live_output_provenance(
        &self,
        start_row: usize,
        start_col: usize,
        boundary_row: usize,
        boundary_col: usize,
    ) -> Option<FinishedOutputProvenance> {
        self.bind_output_provenance(
            start_row,
            self.current_output_start_row_id?,
            start_col,
            self.current_output_extent_row?,
            self.current_output_extent_row_id?,
            self.current_output_extent_col?,
            boundary_row,
            boundary_col,
            self.vt.screen.pending_wrap,
        )
    }

    /// Snapshot one zone's output rows for [`CommandZone::captured_output`]:
    /// the exact live extraction (same trimming, same 1 MiB cap, same
    /// whole-rows-only truncation flag), blank output collapsing to `None`.
    fn capture_zone_output(
        &self,
        start: usize,
        end: usize,
        start_col: usize,
    ) -> (Option<(String, bool)>, Option<Arc<ArchiveAnnotations>>) {
        let mut attributes = ArchiveAnnotationBuilder::default();
        let (out, capped) = self.collect_output_rows(
            start,
            end,
            start_col,
            Self::ZONE_OUTPUT_CAP_BYTES,
            Some(&mut attributes),
        );
        if out.trim().is_empty() {
            (None, None)
        } else {
            let annotations = attributes
                .finish()
                .filter(|annotations| annotations.valid_for(&out))
                .map(Arc::new);
            (Some((out, capped)), annotations)
        }
    }

    /// At the next prompt boundary, render clean-prompt bytes through an
    /// isolated plain terminal model and turn meaningful output into one
    /// commandless block. It is history/UI only: no command-completion/Agent
    /// event is emitted.
    fn finalize_idle_background_output(&mut self) {
        let Some(pending) = self.idle_background_output.take() else {
            return;
        };
        let ZoneState::CommandStarted(prompt_start, _) = self.current_zone_state else {
            return;
        };
        if !pending.anchor_started {
            return;
        }
        let raw = pending.raw_bytes();
        let IdleBackgroundOutput {
            initial_col,
            columns,
            start_row,
            start_row_id,
            start_col,
            last_row,
            last_row_id,
            last_col_end,
            anchor_started: _,
            rows_evicted,
            raw_chunks: _,
            raw_len: _,
            raw_truncated,
        } = pending;
        let (raw, invalid_utf8) = decode_utf8_without_replacement(&raw);
        let (plain, render_truncated) = crate::ansi::terminal_plain_text(
            &raw,
            Self::ZONE_OUTPUT_CAP_BYTES,
            columns,
            initial_col,
        );
        if !plain
            .chars()
            .any(|character| !character.is_whitespace() && !character.is_control())
        {
            return;
        }
        let captured_output = (plain, raw_truncated || invalid_utf8 || render_truncated);
        let cwd = self
            .current_command_cwd
            .clone()
            .or_else(|| self.control_free_osc7_cwd());
        let total_rows = self
            .scrollback
            .len()
            .saturating_add(self.vt.screen.grid.rows());
        let output_end = last_row.saturating_add(1).min(total_rows);
        let (prompt_start, output_start, output_start_col, output_end) = if rows_evicted {
            (0, None, 0, None)
        } else {
            (prompt_start, Some(start_row), start_col, Some(output_end))
        };
        let provenance = (!rows_evicted)
            .then(|| {
                let start_id = start_row_id?;
                let last_id = last_row_id?;
                if self.retained_raw_row(start_row)?.0 != start_id
                    || self.retained_raw_row(last_row)?.0 != last_id
                {
                    return None;
                }
                self.bind_finished_output_provenance(start_row, start_col, last_row, last_col_end)
            })
            .flatten();
        self.push_command_zone_with_provenance(
            CommandZone {
                id: 0,
                prompt_start,
                command_start: None,
                output_start,
                output_start_col,
                output_end,
                exit_code: None,
                command: None,
                duration_ms: None,
                finished_at_ms: Self::wall_clock_ms(),
                command_truncated: false,
                command_exact: false,
                cwd,
                captured_output: Some(captured_output),
                captured_annotations: None,
                captured_output_evicted: false,
                output_source: None,
                source_shell_id: None,
                output_preview: String::new(),
                start_mark_seen: false,
                completion_provenance: crate::block_mode::CompletionProvenance::BoundaryInferred,
                rows_evicted,
            },
            provenance,
        );
    }

    /// The OSC 7 cwd, refused if it carries control characters: a zone cwd
    /// feeds line-oriented consumers (the Markdown export's `- Cwd:` line),
    /// so it gets the same control-free guarantee as the OSC 133 params
    /// (OSC 7 itself only rejects NUL — a path with, say, a newline is still
    /// openable).
    fn control_free_osc7_cwd(&self) -> Option<String> {
        self.current_working_dir.clone().filter(|cwd| {
            !cwd.chars().any(|character| {
                character.is_control()
                    || jterm_core::review_input::is_visual_spoofing_character(character)
            })
        })
    }

    /// Close out a lifecycle whose command really ran (`C` fired) but whose
    /// `D` never arrived (lost in an alt-screen detour, crashed shell
    /// integration) when the next `A` shows up (ember's stale-record rule).
    /// ONLY an un-finalized `OutputStarted` finalizes: `CommandStarted` is
    /// the RESTING state of an idle prompt (`B` fires at prompt-end, `C`
    /// only at execution), and shells re-emit `A`/`B` on every prompt
    /// repaint — readline's ctrl+l, fish re-running `fish_prompt` on
    /// SIGWINCH — so finalizing it would mint one junk zone per redraw.
    /// Pending `PromptStarted`/`CommandStarted` states are silently
    /// discarded, exactly as before the stale-finalize rule existed.
    ///
    /// The finalized zone ends where the new prompt begins, keeps whatever
    /// the shell did report (command text captured at `C`, cwd,
    /// `cmd_truncated`) and invents nothing: no exit code (⇒ the existing
    /// Unknown `?` badge), no duration, no finish timestamp. It does publish a
    /// provenance-tagged completion event so a locally correlated Agent wait
    /// can terminate cleanly; persistence and notifications explicitly accept
    /// only `ShellReported` events.
    fn finalize_stale_zone(&mut self, boundary_row: usize, position: Option<ShellMarkerPosition>) {
        let ZoneState::OutputStarted(prompt_start, cmd_start, out_start) = self.current_zone_state
        else {
            return;
        };
        let command_cwd = self.current_command_cwd.take();
        let cwd = command_cwd.clone().or_else(|| self.control_free_osc7_cwd());
        let output_start_col = self.current_output_start_col.unwrap_or(0);
        let output_end = self.live_output_end_row(boundary_row);
        let provenance = self.bind_live_output_provenance(
            out_start,
            output_start_col,
            boundary_row,
            self.vt.screen.cursor_col,
        );
        let (captured_output, captured_annotations) =
            self.capture_zone_output(out_start, output_end, output_start_col);
        let output_source = self.finish_output_source(position, captured_output.as_ref());
        let zone = CommandZone {
            id: 0, // assigned by push_command_zone
            prompt_start,
            command_start: Some(cmd_start),
            output_start: Some(out_start),
            output_start_col,
            output_end: Some(output_end),
            exit_code: None,
            command: self.zone_command_text(),
            duration_ms: None,
            finished_at_ms: None,
            command_truncated: self.current_command_truncated,
            command_exact: self.current_command_exact,
            cwd,
            captured_output,
            captured_annotations,
            output_source,
            source_shell_id: self.current_command_id.clone(),
            captured_output_evicted: false,
            output_preview: String::new(),
            start_mark_seen: true,
            completion_provenance: crate::block_mode::CompletionProvenance::BoundaryInferred,
            rows_evicted: false,
        };
        self.push_command_zone_with_provenance(zone, provenance);
        let execution_id = self.current_command_id.take();
        let consumed_id = execution_id.clone();
        let agent_generation = self
            .active_agent_execution
            .take()
            .map(|active| active.generation);
        self.record_completed_command(
            cmd_start,
            out_start,
            Some((out_start, output_end, output_start_col)),
            CompletedCommandMetadata {
                exit_code: None,
                duration_ms: None,
                command_cwd,
                execution_id,
                // The shell never reported `D`, so nothing here corresponds to
                // a journal Finish. Publishing durable output against the
                // Start would attribute a boundary guess to jsh's own record.
                lifecycle: None,
                agent_generation,
                completion_provenance: crate::block_mode::CompletionProvenance::BoundaryInferred,
            },
        );
        self.remember_consumed_execution_id(consumed_id.as_deref());
    }

    /// Command line for a finished zone: the exact text captured at `C`
    /// (metadata or prompt-row extraction), or `None` when `C` never fired.
    /// There is deliberately no whole-row fallback: reading raw rows would
    /// scrape the rendered prompt into the "command" (an empty-prompt Enter
    /// under bash-preexec-style integrations emits `D` without `C`), turning
    /// idle prompts into phantom Failed blocks. No `C` means no command, and
    /// the zone classifies as Background. Blank commands also collapse to
    /// `None` so a background zone is recognizable as such.
    fn zone_command_text(&self) -> Option<String> {
        self.current_command_text
            .clone()
            .filter(|command| !command.trim().is_empty())
    }

    fn finish_output_source(
        &mut self,
        position: Option<ShellMarkerPosition>,
        captured_output: Option<&(String, bool)>,
    ) -> Option<CapturedExecutionSource> {
        let (start, end) = self.running_output_source.take().zip(position)?;
        let stream = *self.output_stream.get_or_insert_with(uuid::Uuid::new_v4);
        let mut execution = start.finish(stream, end)?;
        execution.head_dropped = self.current_output_head_dropped;
        execution.tail_dropped = captured_output.is_some_and(|(_, capped)| *capped);
        Some(CapturedExecutionSource {
            execution,
            capture_size: (
                self.vt.screen.grid.row_len() as u16,
                self.vt.screen.grid.rows() as u16,
            ),
        })
    }

    fn wall_clock_ms() -> Option<u64> {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|elapsed| elapsed.as_millis() as u64)
    }

    /// Keep OSC 133 bookkeeping aligned with the buffer after `count` rows
    /// fell off the top of scrollback. Completed zones anchored in the
    /// trimmed region KEEP their entry (id, metadata, captured snapshot) but
    /// lose their rows — v2 dropped the whole zone here, silently emptying
    /// copy/Markdown for old zones; the snapshot taken at finalization is
    /// what makes retention meaningful. The in-progress zone clamps to row
    /// zero so a still-running command keeps producing a usable zone.
    fn bump_history_revision(&mut self) {
        native_retraction::bump(self);
        self.history_revision = self.history_revision.wrapping_add(1).max(1);
        self.visible_cells_cache = None;
        self.projected_viewport_cache = None;
    }

    /// ED 3 ("erase saved lines").
    ///
    /// Honored immediately while the viewport already follows the live bottom,
    /// which is where a user-typed `clear` always runs — typing scrolls to the
    /// bottom first. An app that erases saved lines *while the user is scrolled
    /// back reading them* is a different situation: full-screen TUIs re-lay out
    /// their transcript by emitting `ED 2` + `ED 3` and repainting (codex-cli
    /// does this on every re-render), and obeying that mid-read deleted the
    /// history under the reader and snapped the viewport to the bottom. Defer
    /// instead: remember how many rows the app asked to drop and retire exactly
    /// that prefix once the viewport is back at the bottom, so the app's request
    /// still lands without interrupting the read.
    fn erase_saved_lines(&mut self) {
        native_retraction::bump(self);
        if self.vt.screen.use_alt_buffer && self.inline_cli_owner_active() {
            return;
        }
        if self.scroll_offset > 0 || self.projected_saved_lines_held {
            self.pending_saved_line_purge = self.scrollback.len();
            return;
        }
        self.purge_saved_lines(self.scrollback.len());
    }

    /// Retire the oldest `rows` scrollback rows, rebasing every row-indexed
    /// structure through the shared trim bookkeeping.
    fn purge_saved_lines(&mut self, rows: usize) {
        self.pending_saved_line_purge = 0;
        let rows = rows.min(self.scrollback.len());
        if rows == 0 {
            return;
        }
        self.scrollback.discard_prefix(rows);
        self.on_scrollback_rows_trimmed(rows);
        self.settle_zone_row_trim();
        self.clear_text_selection();
        self.scroll_offset = self.scroll_offset.min(self.scrollback.len());
        self.grid_version = self.grid_version.wrapping_add(1);
        self.visible_cells_cache = None;
    }

    /// Apply a deferred [`Self::erase_saved_lines`] once the viewport follows
    /// the live bottom again.
    fn settle_pending_saved_line_purge(&mut self) {
        if self.vt.screen.use_alt_buffer && self.inline_cli_owner_active() {
            return;
        }
        if self.pending_saved_line_purge > 0
            && self.scroll_offset == 0
            && !self.projected_saved_lines_held
        {
            self.purge_saved_lines(self.pending_saved_line_purge);
        }
    }

    /// Drop captured-output provenance for zones that no longer own live
    /// rows. Callers gate this on an actual eviction: provenance is orphaned
    /// only when a zone flips `rows_evicted`, leaves the bounded deque, or the
    /// deque is cleared outright, and those last two drop provenance
    /// themselves.
    fn drop_orphaned_output_provenance(&mut self) {
        #[cfg(test)]
        PROVENANCE_ORPHAN_SCAN_COUNT.with(|count| count.set(count.get().saturating_add(1)));
        let orphaned: Vec<_> = self
            .finished_output_provenance
            .keys()
            .copied()
            .filter(|zone_id| {
                !self
                    .command_zones
                    .iter()
                    .any(|zone| zone.id == *zone_id && !zone.rows_evicted)
            })
            .collect();
        for zone_id in orphaned {
            self.unregister_finished_output_provenance(zone_id);
        }
    }

    /// Rebase every retained command zone for the rows trimmed since the last
    /// settle, in one pass.
    ///
    /// Applying the accumulated total once is exactly equivalent to applying
    /// it a row at a time: the shift is uniform, and a zone ends up evicted
    /// precisely when its original `prompt_start` is below the total, whether
    /// that total arrives in one step or a thousand.
    fn settle_zone_row_trim(&mut self) {
        let count = std::mem::take(&mut self.pending_zone_row_trim);
        if count == 0 {
            return;
        }
        #[cfg(test)]
        ZONE_REBASE_SCAN_COUNT.with(|scans| scans.set(scans.get().saturating_add(1)));
        // Only a zone flipping to `rows_evicted` can orphan provenance, so the
        // deque-wide provenance rescan is gated on that happening.
        let mut evicted_any = false;
        for zone in &mut self.command_zones {
            if zone.rows_evicted {
                continue;
            }
            if zone.prompt_start < count {
                zone.rows_evicted = true;
                evicted_any = true;
                zone.prompt_start = 0;
                zone.command_start = None;
                zone.output_start = None;
                zone.output_start_col = 0;
                zone.output_end = None;
                continue;
            }
            zone.prompt_start -= count;
            for row in [
                zone.command_start.as_mut(),
                zone.output_start.as_mut(),
                zone.output_end.as_mut(),
            ]
            .into_iter()
            .flatten()
            {
                *row = row.saturating_sub(count);
            }
        }
        if evicted_any {
            self.drop_orphaned_output_provenance();
        }
    }

    fn on_scrollback_rows_trimmed(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        if let Some(floor) = &mut self.inline_cli_launch_floor {
            *floor = floor.saturating_sub(count);
        }
        if let Some((_, floor)) = &mut self.inline_cli_command_scope {
            *floor = floor.saturating_sub(count);
        }
        self.rebase_raw_selection_after_prefix_trim(count);
        // Rows the cap (or any other trim) already dropped are rows a deferred
        // ED 3 must no longer count, or settling it would eat live content.
        self.pending_saved_line_purge = self.pending_saved_line_purge.saturating_sub(count);
        self.bump_history_revision();
        self.kitty_graphics.on_buffer_rows_trimmed(count);
        // The zone rebase is the one part of this that costs O(retained
        // zones), and past the scrollback cap it used to run once per scrolled
        // LINE: 256 zones rewritten for every line of streaming output, on the
        // PTY ingest path, forever. Accumulate the shift instead and apply it
        // once per batch — the same arithmetic, paid once. Everything else
        // here is O(1) and stays immediate, because the live lifecycle state
        // below is read again inside the same batch.
        self.pending_zone_row_trim = self.pending_zone_row_trim.saturating_add(count);
        let live_prompt_trimmed = match self.current_zone_state {
            ZoneState::PromptStarted(prompt_start)
            | ZoneState::CommandStarted(prompt_start, _)
            | ZoneState::OutputStarted(prompt_start, _, _) => prompt_start < count,
            ZoneState::Idle => false,
        };
        let live_output_start_trimmed = matches!(
            self.current_zone_state,
            ZoneState::OutputStarted(_, _, output_start) if output_start < count
        );
        self.current_zone_state = match std::mem::take(&mut self.current_zone_state) {
            ZoneState::Idle => ZoneState::Idle,
            ZoneState::PromptStarted(p) => ZoneState::PromptStarted(p.saturating_sub(count)),
            ZoneState::CommandStarted(p, c) => {
                ZoneState::CommandStarted(p.saturating_sub(count), c.saturating_sub(count))
            }
            ZoneState::OutputStarted(p, c, o) => ZoneState::OutputStarted(
                p.saturating_sub(count),
                c.saturating_sub(count),
                o.saturating_sub(count),
            ),
        };
        self.current_command_extent_row = self
            .current_command_extent_row
            .map(|row| row.saturating_sub(count));
        self.current_output_extent_row = self
            .current_output_extent_row
            .map(|row| row.saturating_sub(count));
        if live_output_start_trimmed {
            self.current_output_start_col = Some(0);
            self.current_output_head_dropped = true;
        }
        if let Some(pending) = self.idle_background_output.as_mut() {
            pending.rows_evicted |= live_prompt_trimmed || pending.start_row < count;
            if pending.start_row < count {
                pending.start_row = 0;
                pending.start_col = 0;
            } else {
                pending.start_row -= count;
            }
            if pending.last_row < count {
                pending.last_row = 0;
            } else {
                pending.last_row -= count;
            }
        }
    }

    /// Inverse of [`Self::on_scrollback_rows_trimmed`] for undo-clear: `count`
    /// rows came back at the front of the buffer, so every anchor into
    /// post-clear rows shifts up to stay on the same text. The restored
    /// structures keep their pre-clear anchors, which name the same rows again
    /// once the prefix is back. `pending_saved_line_purge` deliberately does
    /// not grow: a deferred ED 3 counted rows the application wanted gone,
    /// and an explicit user undo does not re-enlist the restored rows.
    fn on_scrollback_rows_inserted(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        if let Some(floor) = &mut self.inline_cli_launch_floor {
            *floor = floor.saturating_add(count);
        }
        if let Some((_, floor)) = &mut self.inline_cli_command_scope {
            *floor = floor.saturating_add(count);
        }
        if let Some(selection) = self.selection.as_mut() {
            selection.anchor.0 = selection.anchor.0.saturating_add(count);
            selection.active.0 = selection.active.0.saturating_add(count);
        }
        // Rows coming back must not be netted against a trim the zones have
        // not been rebased for yet; the two shifts are over different anchors.
        self.settle_zone_row_trim();
        for zone in &mut self.command_zones {
            if zone.rows_evicted {
                continue;
            }
            zone.prompt_start = zone.prompt_start.saturating_add(count);
            for row in [
                zone.command_start.as_mut(),
                zone.output_start.as_mut(),
                zone.output_end.as_mut(),
            ]
            .into_iter()
            .flatten()
            {
                *row = row.saturating_add(count);
            }
        }
        self.current_zone_state = match std::mem::take(&mut self.current_zone_state) {
            ZoneState::Idle => ZoneState::Idle,
            ZoneState::PromptStarted(p) => ZoneState::PromptStarted(p.saturating_add(count)),
            ZoneState::CommandStarted(p, c) => {
                ZoneState::CommandStarted(p.saturating_add(count), c.saturating_add(count))
            }
            ZoneState::OutputStarted(p, c, o) => ZoneState::OutputStarted(
                p.saturating_add(count),
                c.saturating_add(count),
                o.saturating_add(count),
            ),
        };
        self.current_command_extent_row = self
            .current_command_extent_row
            .map(|row| row.saturating_add(count));
        self.current_output_extent_row = self
            .current_output_extent_row
            .map(|row| row.saturating_add(count));
        if let Some(pending) = self.idle_background_output.as_mut() {
            pending.start_row = pending.start_row.saturating_add(count);
            pending.last_row = pending.last_row.saturating_add(count);
        }
    }

    /// Absolute buffer row of every known shell prompt (OSC 133), oldest
    /// first, including the prompt of a command that is still running.
    fn prompt_rows(&self) -> impl Iterator<Item = usize> + '_ {
        let active = match self.current_zone_state {
            ZoneState::Idle => None,
            ZoneState::PromptStarted(p)
            | ZoneState::CommandStarted(p, _)
            | ZoneState::OutputStarted(p, _, _) => Some(p),
        };
        self.command_zones
            .iter()
            .filter(|zone| !zone.rows_evicted)
            .map(|zone| zone.prompt_start)
            .chain(active)
    }

    /// Whether this pane has seen any OSC 133 prompt mark at all.
    ///
    /// Distinguishes "your shell reports no prompts" from "there is no prompt
    /// in that direction": both make the jump helpers return false, but only
    /// the first is worth telling the user how to fix.
    pub fn has_prompt_marks(&self) -> bool {
        self.prompt_rows().next().is_some()
    }

    /// Plain text of the most recent completed command's output (OSC 133),
    /// soft-wrapped rows joined and per-line trailing padding trimmed.
    /// Returns None when no zone recorded any output or the output is blank.
    /// Capped at 1 MiB so a huge scrollback range cannot balloon a clipboard
    /// write. Reads through the same captured-snapshot-first path as
    /// [`Self::zone_output_text`], so it keeps answering after the zone's
    /// rows fell out of scrollback.
    pub fn last_command_output_text(&self) -> Option<String> {
        let zone = self
            .command_zones
            .iter()
            .rev()
            .find(|zone| zone.captured_output.is_some() || zone.output_start.is_some())?;
        self.zone_output_text(zone.id)
    }

    /// Look up a retained finalized zone by its stable id. This includes a
    /// lifecycle closed at the next prompt after `D` was lost; consult
    /// [`CommandZone::completion_provenance`] when that distinction matters.
    /// `None` means the bounded zone deque no longer retains the id.
    pub fn zone_by_id(&self, id: u64) -> Option<&CommandZone> {
        // IDs increase on append. Checkpoints validate strict sequence order
        // and undo prepends older zones. Gaps are allowed. Search the deque
        // in place so resolving a whole set of folds never rescans each prefix.
        self.command_zones
            .binary_search_by_key(&id, |zone| zone.id)
            .ok()
            .map(|index| &self.command_zones[index])
    }

    #[allow(dead_code)] // Used by the Stage A resolver before consumer wiring lands.
    pub(crate) fn absolute_row_is_wrapped(&self, absolute_row: usize) -> Option<bool> {
        if let Some(line) = self.scrollback.get(absolute_row) {
            return Some(line.is_wrapped);
        }
        let row = absolute_row.checked_sub(self.scrollback.len())?;
        self.vt.screen.grid.row_wrapped.get(row).copied()
    }

    fn retained_raw_row(&self, absolute_row: usize) -> Option<(RawRowId, usize)> {
        if let Some(line) = self.scrollback.get(absolute_row) {
            return Some((line.raw_row_id(), line.columns()));
        }
        let grid_row = absolute_row.checked_sub(self.scrollback.len())?;
        Some((
            self.vt.screen.grid.raw_row_id(grid_row)?,
            self.vt.screen.grid.row_len(),
        ))
    }

    #[allow(dead_code)] // Used by the Stage A resolver before consumer wiring lands.
    fn retained_cell_is_wide_continuation(&self, absolute_row: usize, col: usize) -> Option<bool> {
        if let Some(line) = self.scrollback.get(absolute_row) {
            return decompress_history_row(line)
                .get(col)
                .map(|cell| cell.flags.wide_continuation());
        }
        let grid_row = absolute_row.checked_sub(self.scrollback.len())?;
        (col < self.vt.screen.grid.row_len()).then(|| {
            self.vt
                .screen
                .grid
                .get(grid_row, col)
                .flags
                .wide_continuation()
        })
    }

    /// Resolve a finalized zone's live output rows to stable, exact raw-cell
    /// boundaries. Trimmed, malformed, empty, or untracked ranges fail closed.
    /// If the recorded start cuts a wide glyph, the range expands left to hide
    /// the complete glyph. The end is encoded on the last included row so an
    /// output ending at the bottom of the document needs no fictitious next id.
    #[allow(dead_code)] // Public range API; collapse projection shares its resolver.
    pub fn finished_output_range(&self, zone_id: u64) -> Option<FinishedOutputRange> {
        self.resolve_finished_output(zone_id)
            .map(|resolved| resolved.range)
    }

    fn resolve_finished_output(&self, zone_id: u64) -> Option<ResolvedCollapse> {
        let zone = self.zone_by_id(zone_id)?;
        if zone.rows_evicted {
            return None;
        }
        let provenance = self.finished_output_provenance.get(&zone_id)?;
        let first = *provenance.row_ids.first()?;
        let last = *provenance.row_ids.last()?;
        let recorded_start = zone.output_start?;
        let row_count = provenance.row_ids.len();
        if zone.output_end?.checked_sub(recorded_start)? != row_count
            || provenance.range.zone_id != zone_id
            || !first.is_tracked()
            || !last.is_tracked()
            || provenance.range.start.row != first
            || provenance.range.end.row != last
        {
            return None;
        }
        let history_rows = self.scrollback.len();
        let total_rows = history_rows.checked_add(self.vt.screen.grid.rows())?;
        let start_absolute = if self.retained_raw_row(recorded_start)?.0 == first {
            recorded_start
        } else {
            // A physical line edit moves live identities, not archived rows.
            // Keep the normal positional lookup fast and never scan history
            // to repair a stale live position.
            if recorded_start < history_rows {
                return None;
            }
            let live = self
                .vt
                .screen
                .grid
                .row_ids()
                .iter()
                .position(|id| *id == first)?;
            history_rows.checked_add(live)?
        };
        let end_absolute = start_absolute.checked_add(row_count)?;
        if end_absolute > total_rows {
            return None;
        }
        for (offset, expected) in provenance.row_ids.iter().copied().enumerate() {
            if self.retained_raw_row(start_absolute + offset)?.0 != expected {
                return None;
            }
        }
        let start_width = self.retained_raw_row(start_absolute)?.1;
        let end_width = self.retained_raw_row(end_absolute - 1)?.1;
        if provenance.range.start.col > start_width || provenance.range.end.col > end_width {
            return None;
        }
        Some(ResolvedCollapse {
            range: provenance.range,
            start_absolute,
            end_absolute: end_absolute - 1,
        })
    }

    /// Remove every finalized OSC 133 block while leaving the live prompt (or
    /// the command currently running) intact. This is the terminal-state half
    /// of Warp's "Clear Blocks" action.
    ///
    /// Sending form-feed or ED 2 to the PTY is deliberately not involved: a
    /// foreground program may own stdin, and ED 2 archives the visible screen
    /// in this emulator. Instead, discard only buffer rows older than the live
    /// OSC 133 lifecycle, blank completed rows that still occupy the grid, and
    /// rebase the lifecycle's absolute row anchors by the removed scrollback.
    /// The zone id counter remains monotonic so a stale UI id can never target
    /// a block created after the clear.
    ///
    /// Everything removed is stashed in [`Self::cleared_blocks`] so
    /// [`Self::undo_clear_completed_blocks`] can rebuild it.
    pub fn clear_completed_blocks(&mut self) -> usize {
        native_retraction::bump(self);
        let cleared = self.command_zones.len();
        if cleared == 0 {
            return 0;
        }

        let old_scrollback_len = self.scrollback.len();
        let live_start = match self.current_zone_state {
            ZoneState::PromptStarted(prompt_start)
            | ZoneState::CommandStarted(prompt_start, _)
            | ZoneState::OutputStarted(prompt_start, _, _) => Some(prompt_start),
            ZoneState::Idle => None,
        };

        // Retain the live lifecycle's tail if it has itself scrolled above the
        // grid. With no live lifecycle, every displayed row belongs to history.
        let retained_scrollback_start = live_start
            .map(|start| start.min(old_scrollback_len))
            .unwrap_or(old_scrollback_len);
        let completed_grid_rows = live_start
            .map(|start| start.saturating_sub(old_scrollback_len))
            .unwrap_or(self.vt.screen.grid.rows())
            .min(self.vt.screen.grid.rows());

        // Prepare the reversible copy before changing any live rows or moving
        // ownership of the existing history. Under process pressure the old
        // view and existing undo remain valid rather than dropping half of
        // a clear operation.
        let mut stashed_grid_rows = self.scrollback.empty_sibling();
        for row in 0..completed_grid_rows {
            if !stashed_grid_rows.push_back(self.vt.screen.archive_frost_legacy_row(row)) {
                return 0;
            }
        }

        // Stash everything the clear removes. The stash is single-level: only
        // a clear that actually removed blocks replaces it, so a reflexive
        // second Clear Blocks cannot destroy the snapshot (anvil's rule).
        let stashed_placements: Vec<KittyPlacement> = self
            .kitty_graphics
            .placements_on(false)
            .filter(|placement| live_start.is_none_or(|start| placement.buffer_row < start))
            .cloned()
            .collect();
        let mut stashed_image_ids: Vec<u32> = stashed_placements
            .iter()
            .map(|placement| placement.image_id)
            .collect();
        stashed_image_ids.sort_unstable();
        stashed_image_ids.dedup();
        let stashed_images: Vec<(u32, KittyImage)> = stashed_image_ids
            .into_iter()
            .filter_map(|id| {
                self.kitty_graphics
                    .get_image(id)
                    .map(|image| (id, image.clone()))
            })
            .collect();
        // Blanked grid rows keep their original row identities in the stash so
        // restored output provenance still validates; the blank rows left on
        // the grid get fresh identities below, since a dead row's id must not
        // alias when the row is reused (the scroll/erase rule).
        self.cleared_blocks = Some(ClearedBlocksSnapshot {
            scrollback: self
                .scrollback
                .take_charged_prefix(retained_scrollback_start),
            grid_rows: stashed_grid_rows,
            zones: std::mem::take(&mut self.command_zones),
            provenance: std::mem::take(&mut self.finished_output_provenance),
            captured_output_bytes: std::mem::take(&mut self.captured_output_bytes),
            placements: stashed_placements,
            images: stashed_images,
        });

        self.finished_output_owners.clear();
        self.invalidate_provenance_projection();
        self.kitty_graphics
            .retain_placements_from_buffer_row(live_start);
        self.on_scrollback_rows_trimmed(retained_scrollback_start);
        self.settle_zone_row_trim();

        if completed_grid_rows > 0 {
            let blank = TerminalCell::default();
            for row in 0..completed_grid_rows {
                self.vt.screen.grid[row].fill(blank);
                self.vt.screen.grid.row_wrapped[row] = false;
                self.vt.screen.grid.row_ids_mut()[row] = RawRowId::allocate_process_unique();
            }
            self.mark_rows_dirty(0, completed_grid_rows - 1);
        } else {
            // Scrollback-only deletion still changes the visible buffer.
            self.grid_version = self.grid_version.wrapping_add(1);
            self.visible_cells_cache = None;
        }

        self.clear_text_selection();
        self.scroll_offset = 0;
        self.last_archived_screen_snapshot.clear();
        self.last_synced_primary_screen_snapshot.clear();
        self.mark_completed_history_changed();
        cleared
    }

    /// Rebuild the blocks removed by the most recent
    /// [`Self::clear_completed_blocks`]. They are older than anything produced
    /// since, so their rows are prepended to scrollback and their zones
    /// re-enter ahead of the current ones under their original absolute
    /// anchors; zones created after the clear and the live lifecycle shift up
    /// by the reinserted row count. Returns how many zones were restored.
    ///
    /// Single-level: the stash is consumed on the way out. While an
    /// alt-screen app owns the viewport the stash is kept instead, so undo
    /// still works after it exits (anvil's rule).
    pub fn undo_clear_completed_blocks(&mut self) -> usize {
        native_retraction::bump(self);
        if self.vt.screen.use_alt_buffer {
            return 0;
        }
        let Some(snapshot) = self.cleared_blocks.take() else {
            return 0;
        };
        let restored_rows = snapshot.scrollback.len() + snapshot.grid_rows.len();
        if restored_rows > 0 {
            self.on_scrollback_rows_inserted(restored_rows);
            self.scrollback.prepend_charged(snapshot.grid_rows);
            self.scrollback.prepend_charged(snapshot.scrollback);
        }
        self.kitty_graphics.restore_cleared_placements(
            restored_rows,
            snapshot.placements,
            snapshot.images,
        );

        self.captured_output_bytes = self
            .captured_output_bytes
            .saturating_add(snapshot.captured_output_bytes);
        for (id, provenance) in snapshot.provenance {
            self.register_finished_output_provenance(id, provenance);
        }
        let mut restored = snapshot.zones.len();
        for zone in snapshot.zones.into_iter().rev() {
            self.command_zones.push_front(zone);
        }

        // The combined history can exceed the buffer's own caps. Evict from
        // the oldest (the restored prefix) first, mirroring anvil's retention
        // plan on restore with the push path's cap bookkeeping.
        while self.command_zones.len() > MAX_COMMAND_ZONES {
            if let Some(evicted) = self.command_zones.pop_front() {
                self.unregister_finished_output_provenance(evicted.id);
                self.captured_output_bytes = self
                    .captured_output_bytes
                    .saturating_sub(evicted.captured_bytes());
                restored = restored.saturating_sub(1);
            }
        }
        let trimmed = self.scrollback.trim_oldest(self.max_scrollback);
        self.on_scrollback_rows_trimmed(trimmed);
        self.settle_zone_row_trim();
        self.enforce_captured_output_budget(Self::MAX_CAPTURED_OUTPUT_BYTES);

        self.bump_history_revision();
        self.grid_version = self.grid_version.wrapping_add(1);
        self.visible_cells_cache = None;
        self.mark_completed_history_changed();
        restored
    }

    /// Plain text of one zone's output (same trimming and 1 MiB cap as
    /// [`Self::last_command_output_text`]). `None` when the zone is gone,
    /// recorded no output range, or the output is blank.
    pub fn zone_output_text(&self, id: u64) -> Option<String> {
        self.zone_output_text_capped(id).map(|(text, _)| text)
    }

    /// [`Self::zone_output_text`] plus a truncation flag: `true` when the
    /// 1 MiB cap cut whole output rows off the end (the Markdown export
    /// reports it as `- Note: output truncated`). The extraction never cuts
    /// mid-row, so the flag is exact: it is set only when rows were skipped.
    ///
    /// The snapshot captured at finalization wins over live extraction when
    /// both exist (ember's captured-first rule — one consistent answer, and
    /// it survives scrollback trimming). Live extraction only serves command
    /// zones whose snapshot was evicted by the byte budget while their rows
    /// are still present. A commandless background block never falls back to
    /// the grid because its isolated raw-byte reconstruction is authoritative
    /// (cursor repainting can leave different stale cells in the live grid).
    pub fn zone_output_text_capped(&self, id: u64) -> Option<(String, bool)> {
        let zone = self.zone_by_id(id)?;
        if let Some((text, truncated)) = &zone.captured_output {
            return Some((text.clone(), *truncated));
        }
        if zone.command.is_none() && zone.captured_output_evicted {
            return None;
        }
        let start = zone.output_start?;
        let end = zone.output_end.unwrap_or(start);
        let (out, capped) = self.rows_text_from_column(
            start,
            end,
            zone.output_start_col,
            Self::ZONE_OUTPUT_CAP_BYTES,
        );
        if out.trim().is_empty() {
            None
        } else {
            Some((out, capped))
        }
    }

    /// Export-oriented form of [`Self::zone_output_text_capped`]. `None`
    /// means the zone id itself is no longer retained. [`ZoneOutputExport::Empty`]
    /// means the retained zone never had non-blank output; `Unavailable`
    /// means a non-blank snapshot was budget-evicted and live rows can no
    /// longer supply it.
    pub(crate) fn zone_output_export_capped(&self, id: u64) -> Option<ZoneOutputExport> {
        let zone = self.zone_by_id(id)?;
        match self.zone_output_text_capped(id) {
            Some((text, truncated)) => Some(ZoneOutputExport::Available { text, truncated }),
            None if zone.captured_output_evicted => Some(ZoneOutputExport::Unavailable),
            None => Some(ZoneOutputExport::Empty),
        }
    }

    /// Absolute buffer row where the requested 1-based logical output line
    /// begins. Soft-wrapped physical rows stay in the same logical line; only
    /// a physical row without the wrapped flag advances the line number.
    ///
    /// This is intentionally a live-row lookup, not a snapshot lookup: a zone
    /// whose rows were evicted still has searchable/copyable captured text but
    /// no buffer position that can safely be revealed.
    pub fn zone_output_line_row(&self, id: u64, line_no: usize) -> Option<usize> {
        if line_no == 0 {
            return None;
        }
        let zone = self.zone_by_id(id)?;
        if zone.rows_evicted {
            return None;
        }
        let start = zone.output_start?;
        let total_rows = self
            .scrollback
            .len()
            .saturating_add(self.vt.screen.grid.rows());
        let end = zone.output_end?.min(total_rows);
        if start >= end {
            return None;
        }
        if line_no == 1 {
            return Some(start);
        }

        let mut logical_line = 1usize;
        for row in start..end.saturating_sub(1) {
            let wrapped = if row < self.scrollback.len() {
                self.scrollback[row].is_wrapped
            } else {
                self.vt
                    .screen
                    .grid
                    .row_wrapped
                    .get(row - self.scrollback.len())
                    .copied()
                    .unwrap_or(false)
            };
            if !wrapped {
                logical_line += 1;
                if logical_line == line_no {
                    return Some(row + 1);
                }
            }
        }
        None
    }

    /// Absolute physical buffer row containing the start of a cached search
    /// match within one logical output line. `line_no` is 1-based;
    /// `match_start..match_end` is a 0-based, end-exclusive Unicode-scalar
    /// range in the original logical line returned by output extraction.
    ///
    /// The walk deliberately mirrors [`Self::rows_text_from_column`]: the
    /// first output row begins at its recorded column, wide-continuation cells
    /// do not become characters, soft-wrapped rows concatenate, and only hard
    /// row endings trim trailing spaces. The complete range is validated even
    /// though only its start row is returned. Thus a captured snapshot which
    /// outlived trimming or no longer agrees with live rows fails closed with
    /// `None` instead of scrolling to an unrelated physical row.
    pub fn zone_output_match_row(
        &self,
        id: u64,
        line_no: usize,
        match_start: usize,
        match_end: usize,
    ) -> Option<usize> {
        if line_no == 0 || match_start >= match_end {
            return None;
        }
        let (output_start, output_start_col, output_end) = {
            let zone = self.zone_by_id(id)?;
            if zone.rows_evicted {
                return None;
            }
            (zone.output_start?, zone.output_start_col, zone.output_end?)
        };
        let total_rows = self
            .scrollback
            .len()
            .saturating_add(self.vt.screen.grid.rows());
        let end = output_end.min(total_rows);
        let line_start = self.zone_output_line_row(id, line_no)?;
        if line_start >= end {
            return None;
        }

        let segment_len = |cells: &[TerminalCell], first_col: usize, wrapped: bool| {
            let mut chars = 0usize;
            let mut through_last_non_space = 0usize;
            for cell in cells.iter().skip(first_col.min(cells.len())) {
                if cell.flags.wide_continuation() {
                    continue;
                }
                chars += 1;
                if cell.character != ' ' {
                    through_last_non_space = chars;
                }
            }
            if wrapped {
                chars
            } else {
                through_last_non_space
            }
        };

        let mut remaining_start = match_start;
        let mut remaining_end = match_end;
        let mut target_row = None;
        for row in line_start..end {
            let first_col = if row == output_start {
                output_start_col
            } else {
                0
            };
            let (wrapped, chars) = if row < self.scrollback.len() {
                let line = &self.scrollback[row];
                let cells = decompress_history_row(line);
                (
                    line.is_wrapped,
                    segment_len(&cells, first_col, line.is_wrapped),
                )
            } else {
                let grid_row = row - self.scrollback.len();
                let wrapped = *self.vt.screen.grid.row_wrapped.get(grid_row)?;
                let cells = self.vt.screen.grid.row_slice(grid_row)?;
                (wrapped, segment_len(cells, first_col, wrapped))
            };

            if target_row.is_none() && remaining_start < chars {
                target_row = Some(row);
            }
            if remaining_end <= chars {
                return target_row;
            }
            if !wrapped {
                return None;
            }
            remaining_start = remaining_start.saturating_sub(chars);
            remaining_end = remaining_end.saturating_sub(chars);
        }
        None
    }

    /// The OLDEST completed zone that failed (exit reported and nonzero) —
    /// "jump to first failed" starts at the earliest failure still in scope.
    pub fn first_failed_zone(&self) -> Option<&CommandZone> {
        self.command_zones.iter().find(|zone| {
            matches!(
                crate::block_mode::classify(zone.command.as_deref(), zone.exit_code),
                crate::block_mode::BlockOutcome::Failed(_)
            )
        })
    }

    /// Absolute prompt row of a command currently executing (`C` seen, `D`
    /// still pending); its block stripe runs from here to the buffer bottom.
    pub fn running_zone_start(&self) -> Option<usize> {
        match self.current_zone_state {
            ZoneState::OutputStarted(prompt_start, _, _) => Some(prompt_start),
            _ => None,
        }
    }

    /// Absolute prompt row of a live prompt still being edited (OSC 133 `A`
    /// or `B` seen, no `C` yet). Gets a block separator but no stripe.
    pub fn live_prompt_row(&self) -> Option<usize> {
        match self.current_zone_state {
            ZoneState::PromptStarted(prompt_start) | ZoneState::CommandStarted(prompt_start, _) => {
                Some(prompt_start)
            }
            _ => None,
        }
    }

    /// Furthest absolute row still owned by the active primary-screen
    /// lifecycle. Cursor motion may move back above text already painted by a
    /// running command (for example CUP-based progress UIs), so application
    /// mouse routing must retain the greater of the cursor and recorded write
    /// extent instead of shrinking with the cursor.
    pub fn active_app_extent_row(&self) -> Option<usize> {
        let lifecycle_start = match self.current_zone_state {
            ZoneState::PromptStarted(prompt_start)
            | ZoneState::CommandStarted(prompt_start, _)
            | ZoneState::OutputStarted(prompt_start, _, _) => prompt_start,
            ZoneState::Idle => return None,
        };
        let cursor = self
            .scrollback
            .len()
            .saturating_add(self.vt.screen.cursor_row);
        let written = match self.current_zone_state {
            ZoneState::CommandStarted(_, _) => self.current_command_extent_row,
            ZoneState::OutputStarted(_, _, _) => self.current_output_extent_row,
            ZoneState::PromptStarted(_) | ZoneState::Idle => None,
        };
        let last_row = self
            .scrollback
            .len()
            .saturating_add(self.vt.screen.grid.rows())
            .saturating_sub(1);
        Some(
            written
                .unwrap_or(cursor)
                .max(cursor)
                .max(lifecycle_start)
                .min(last_row),
        )
    }

    /// Whether Block Mode has any retained row partition to distinguish
    /// static history from the active application surface. Without usable OSC
    /// 133 evidence, mouse routing falls back to the ordinary full grid.
    pub fn has_usable_block_partitions(&self) -> bool {
        !matches!(self.current_zone_state, ZoneState::Idle)
            || self.command_zones.iter().any(|zone| !zone.rows_evicted)
    }

    /// Capture one finished OSC 133 command for the AI agent queue. The
    /// command line spans `cmd_start..cmd_end`; `output` gives the output row
    /// range when the shell reported one.
    fn record_completed_command(
        &mut self,
        cmd_start: usize,
        cmd_end: usize,
        output: Option<(usize, usize, usize)>,
        metadata: CompletedCommandMetadata,
    ) {
        const MAX_COMMAND_BYTES: usize = 16 * 1024;
        const MAX_OUTPUT_BYTES: usize = 256 * 1024;
        let command_capture_truncated = self.current_command_truncated;
        let command = self.current_command_text.take().unwrap_or_else(|| {
            self.rows_text(cmd_start, cmd_end, MAX_COMMAND_BYTES)
                .0
                .trim()
                .to_string()
        });
        // CompletedCommand has no command-truncation bit and feeds Agent,
        // persistent history, and notifications as executable-looking text.
        // Keep the bounded prefix on the CommandZone, but never publish it to
        // those consumers as if it were the complete command.
        if command.is_empty() || command_capture_truncated {
            return;
        }
        let output_available = output.is_some();
        let (output, truncated) = output
            .map(|(start, end, start_col)| {
                self.rows_text_from_column(start, end, start_col, MAX_OUTPUT_BYTES)
            })
            .unwrap_or_default();
        if self.pending_completed_commands.len() >= MAX_PENDING_COMPLETED_COMMANDS {
            self.pending_completed_commands.pop_front();
        }
        let total_bytes = output.len();
        self.pending_completed_commands.push_back(CompletedCommand {
            command,
            command_cwd: metadata.command_cwd,
            exit_code: metadata.exit_code,
            output,
            id: metadata.execution_id,
            lifecycle: metadata.lifecycle,
            agent_generation: metadata.agent_generation,
            output_available,
            truncated,
            total_bytes,
            duration_ms: metadata.duration_ms,
            completion_provenance: metadata.completion_provenance,
        });
    }

    fn queue_agent_termination(
        &mut self,
        command: String,
        generation: u64,
        execution_id: Option<String>,
    ) {
        if self.pending_completed_commands.len() >= MAX_PENDING_COMPLETED_COMMANDS {
            self.pending_completed_commands.pop_front();
        }
        self.pending_completed_commands.push_back(CompletedCommand {
            command,
            command_cwd: None,
            exit_code: None,
            output: String::new(),
            id: execution_id.clone(),
            // A termination frost synthesized, not a shell-reported `D`.
            lifecycle: None,
            agent_generation: Some(generation),
            output_available: false,
            truncated: false,
            total_bytes: 0,
            duration_ms: None,
            completion_provenance: crate::block_mode::CompletionProvenance::BoundaryInferred,
        });
        self.remember_consumed_execution_id(execution_id.as_deref());
    }

    fn record_abandoned_armed_agent_command(&mut self) {
        let Some(armed) = self.armed_agent_execution.take() else {
            return;
        };
        let execution_id = self.current_command_id.clone();
        self.queue_agent_termination(armed.command, armed.generation, execution_id);
    }

    /// Publish a lifecycle termination for a locally authorized Agent command
    /// before RIS clears terminal state. Prefer an execution correlated at C;
    /// otherwise seal an approval still armed at the prompt. Neither path
    /// supplies an invented exit status or output.
    fn record_reset_interrupted_agent_command(&mut self) {
        if let Some(active) = self.active_agent_execution.take() {
            let execution_id = active
                .execution_id
                .or_else(|| self.current_command_id.clone());
            self.queue_agent_termination(
                self.current_command_text.clone().unwrap_or_default(),
                active.generation,
                execution_id,
            );
        } else {
            self.record_abandoned_armed_agent_command();
        }
    }

    /// Drain commands finished since the last call (for the AI agent panel).
    pub fn take_completed_commands(&mut self) -> Vec<CompletedCommand> {
        self.pending_completed_commands.drain(..).collect()
    }

    /// True while an OSC 133 execution is in flight (`C` seen, `D` not yet) —
    /// the bottom bar's "running" state.
    pub fn is_command_running(&self) -> bool {
        self.current_command_started_at.is_some()
    }

    /// Shell-reported command text from the current OSC 133 C..D interval.
    /// This lets the host preserve native TUI space before the /proc poll.
    pub fn running_command_text(&self) -> Option<&str> {
        self.is_command_running()
            .then_some(self.current_command_text.as_deref())
            .flatten()
    }

    /// Elapsed wall time for the live OSC 133 command. This is renderer-only
    /// state: the completed zone still prefers a shell-reported duration at
    /// `D`, while the live block badge uses this local monotonic clock.
    pub fn running_duration_ms(&self) -> Option<u64> {
        self.current_command_started_at
            .map(|started| u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX))
    }

    /// Plain text of the absolute buffer rows `start..end` (scrollback plus
    /// live grid), soft-wrapped rows joined, per-line trailing padding
    /// trimmed, and the total capped at `max_bytes`. The second return is
    /// `true` when the cap dropped remaining rows (rows are never cut
    /// mid-segment, so text is only ever lost whole rows at a time).
    pub(crate) fn rows_text(&self, start: usize, end: usize, max_bytes: usize) -> (String, bool) {
        self.rows_text_from_column(start, end, 0, max_bytes)
    }

    /// [`Self::rows_text`] with an exact first-row column. Background output
    /// may begin beside a still-visible prompt, so starting at column zero
    /// would leak prompt furniture into copy/search/export.
    fn rows_text_from_column(
        &self,
        start: usize,
        end: usize,
        start_col: usize,
        max_bytes: usize,
    ) -> (String, bool) {
        self.collect_output_rows(start, end, start_col, max_bytes, None)
    }

    fn collect_output_rows(
        &self,
        start: usize,
        end: usize,
        start_col: usize,
        max_bytes: usize,
        mut annotations: Option<&mut ArchiveAnnotationBuilder>,
    ) -> (String, bool) {
        let scrollback_len = self.scrollback.len();
        let end = end.min(scrollback_len + self.vt.screen.grid.rows());
        if end <= start {
            return (String::new(), false);
        }
        let mut out = String::new();
        let mut capped = false;
        for abs_row in start..end {
            let (cells, wrapped) = if abs_row < scrollback_len {
                let line = &self.scrollback[abs_row];
                (Cow::Owned(decompress_history_row(line)), line.is_wrapped)
            } else {
                let grid_row = abs_row - scrollback_len;
                if grid_row >= self.vt.screen.grid.rows() {
                    break;
                }
                (
                    Cow::Borrowed(&self.vt.screen.grid[grid_row]),
                    self.vt.screen.grid.row_wrapped[grid_row],
                )
            };
            let first_col = if abs_row == start {
                start_col.min(cells.len())
            } else {
                0
            };
            let cells = &cells[first_col..];
            let column_end = if wrapped {
                cells.len()
            } else {
                cells
                    .iter()
                    .rposition(|cell| !cell.flags.wide_continuation() && cell.character != ' ')
                    .map_or(0, |last| last + 1)
            };
            let visible = cells[..column_end]
                .iter()
                .filter(|cell| !cell.flags.wide_continuation());
            let row_bytes: usize = visible.clone().map(|cell| cell.character.len_utf8()).sum();
            if out.len().saturating_add(row_bytes) > max_bytes {
                capped = true;
                break;
            }
            for cell in visible {
                let start = out.len();
                out.push(cell.character);
                if let Some(attributes) = annotations.as_deref_mut() {
                    let link = self.osc8.resolve(cell.hyperlink_id);
                    attributes.push(
                        start..out.len(),
                        ArchiveStyle::from_rendition(
                            cell.foreground,
                            cell.background,
                            Color::Default,
                            cell.flags,
                        ),
                        link,
                    );
                }
            }
            if !wrapped && abs_row + 1 < end {
                if out.len() == max_bytes {
                    capped = true;
                    break;
                }
                out.push('\n');
            }
        }
        (out, capped)
    }

    /// Scroll so the closest prompt above the current view lands at the top
    /// of the viewport. Returns true when the viewport moved.
    pub fn jump_to_prev_prompt(&mut self) -> bool {
        let start = self.viewport_absolute_start();
        let Some(target) = self.prompt_rows().filter(|&row| row < start).max() else {
            return false;
        };
        let before = self.scroll_offset;
        self.set_scroll_offset(self.scrollback.len().saturating_sub(target));
        self.scroll_offset != before
    }

    /// Scroll so the closest prompt below the current view lands at the top
    /// of the viewport; past the last prompt this returns to the live view.
    /// Returns true when the viewport moved.
    pub fn jump_to_next_prompt(&mut self) -> bool {
        if self.scroll_offset == 0 {
            return false;
        }
        let start = self.viewport_absolute_start();
        let before = self.scroll_offset;
        match self.prompt_rows().filter(|&row| row > start).min() {
            Some(target) if target < self.scrollback.len() => {
                self.set_scroll_offset(self.scrollback.len() - target);
            }
            _ => self.scroll_to_bottom(),
        }
        self.scroll_offset != before
    }

    fn handle_osc_52(&mut self, value: &str) {
        self.osc52.admit(
            value,
            self.osc_reply_terminator,
            Self::decode_base64,
            jterm_core::review_input::is_visual_spoofing_character,
        );
    }

    #[cfg(test)]
    fn original_handle_osc_52(&mut self, value: &str) {
        // OSC 52 format: <selection>;<base64-data>
        // selection: c=clipboard, p=primary, s=select (we treat all as clipboard)
        // data: ? means query, base64 means set
        //
        // Cap on payload size: a remote process should not be able to push
        // arbitrary multi-MB blobs into the host clipboard. xterm uses 100 KB
        // by default; we match that.
        const OSC52_MAX_BYTES: usize = 100 * 1024;
        if let Some((_sel, data)) = value.split_once(';') {
            if data == "?" {
                // Query: signal main loop to read clipboard and respond
                if self.osc52.pending_queries.len() < 8 {
                    self.osc52
                        .pending_queries
                        .push_back(self.osc_reply_terminator);
                }
            } else if !data.is_empty() {
                if data.len() > OSC52_MAX_BYTES.saturating_mul(4) / 3 + 8 {
                    // Reject before even attempting to decode.
                    crate::debug_log!(
                        "[OSC52] rejecting clipboard set: encoded {} bytes exceeds limit",
                        data.len()
                    );
                    return;
                }
                // Set: decode base64 and store for main loop to apply
                if let Some(decoded) = Self::decode_base64(data) {
                    if decoded.len() <= OSC52_MAX_BYTES
                        && !Self::osc52_clipboard_text_is_unsafe(&decoded)
                    {
                        self.osc52.pending_set = Some(decoded);
                    } else if decoded.len() > OSC52_MAX_BYTES {
                        crate::debug_log!(
                            "[OSC52] rejecting clipboard set: decoded {} bytes exceeds {}",
                            decoded.len(),
                            OSC52_MAX_BYTES
                        );
                    }
                }
            }
        }
    }

    fn handle_osc_5522(&mut self, metadata: &str, _payload: Option<&str>) {
        crate::debug_log!(
            "[OSC5522] metadata={} payload_bytes={}",
            crate::debug::format_bytes(metadata.as_bytes()),
            _payload.map_or(0, str::len)
        );
        if let Some(status) = self.osc5522.admit(
            metadata,
            Self::decode_base64,
            jterm_core::review_input::is_visual_spoofing_character,
        ) {
            self.append_osc_5522_status(status, None);
        }
    }

    /// The cwd the child last reported through OSC 7, if any.
    pub fn current_working_dir(&self) -> Option<&str> {
        self.current_working_dir.as_deref()
    }

    fn observe_organism_idle_cwd(&mut self, cwd: Option<&str>) {
        let bounded = cwd.filter(|cwd| {
            cwd.starts_with('/')
                && cwd.len() <= 2048
                && jterm_core::execution_journal::is_valid_jsh_cwd(cwd)
        });
        if self.organism_idle_cwd.as_deref() != bounded {
            self.organism_idle_cwd = bounded.map(str::to_owned);
        }
    }

    /// Fresh, bounded directory evidence for the idle companion only. This
    /// never falls back to a previous command or to the sticky process cache.
    pub(crate) fn organism_idle_working_dir(&self) -> Option<&str> {
        if self.vt.screen.use_alt_buffer
            || self.prompt_submission_pending
            || !matches!(self.current_zone_state, ZoneState::CommandStarted(_, _))
        {
            return None;
        }
        self.organism_idle_cwd.as_deref()
    }

    /// Decode an OSC 7 payload into a local filesystem path.
    ///
    /// Accepts `file://host/%-encoded-path` or a bare absolute path. A non-local
    /// hostname is rejected, and that check is not optional: this value drives
    /// the file-tree sidebar and the cwd a split inherits, so without it a shell
    /// on the far side of ssh could point the sidebar at any local directory it
    /// named — and the session snapshot would restore the next launch there.
    fn decode_osc7_cwd(value: &str) -> Option<String> {
        jterm_engine::shell_markers::decode_osc7_cwd(
            value,
            Self::osc7_host_is_local,
            jterm_core::review_input::is_visual_spoofing_character,
        )
    }

    fn osc7_host_is_local(host: &str) -> bool {
        if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
            return true;
        }
        let local_hostname = std::env::var("HOSTNAME").ok().or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|hostname| hostname.trim().to_string())
        });
        local_hostname.is_some_and(|local| host.eq_ignore_ascii_case(&local))
    }

    fn sanitized_title(title: &str) -> String {
        title
            .chars()
            // Titles are rendered in trusted app chrome. Drop line/layout
            // controls and replace visual spoofing so PTY output cannot
            // create multiline tabs or visually reorder the window title.
            .filter_map(|ch| {
                if ch.is_control() {
                    None
                } else if jterm_core::review_input::is_visual_spoofing_character(ch) {
                    Some('\u{fffd}')
                } else {
                    Some(ch)
                }
            })
            .take(MAX_TERMINAL_TITLE_CHARS)
            .collect()
    }

    fn accepted_title(title: &str) -> Option<String> {
        let title = Self::sanitized_title(title);
        if title.contains('\u{fffd}') {
            None
        } else {
            Some(title)
        }
    }

    /// Borrow the accepted window title without a host mirror.
    pub fn window_title(&self) -> &str {
        &self.titles.window_title
    }

    fn handle_window_ops(&mut self, params: &[u16]) {
        use jterm_engine::native_window_ops::{
            apply_native_window_op, NativeWindowGeometry, NativeWindowPixels,
        };
        let (columns, rows) = self.get_dimensions();
        apply_native_window_op(
            params,
            NativeWindowGeometry {
                columns,
                rows,
                pixels: NativeWindowPixels::Viewport {
                    width: self.viewport_pixel_width,
                    height: self.viewport_pixel_height,
                },
            },
            &mut self.titles,
            Self::sanitized_title,
            &mut self.output_buffer,
        );
    }

    fn move_vertical(&mut self, motion: VerticalMotion) {
        if let Some(direction) = self.vt.screen.frost_legacy_vertical_cursor_motion(motion) {
            self.scroll_region_one(direction);
        }
    }

    /// Merge a zero-width combining mark into the preceding base cell when the
    /// pair has a single precomposed form (NFC); otherwise drop it.
    #[cfg(test)]
    fn combine_with_previous(&mut self, mark: char) {
        if let Some(effect) = self.vt.screen.compose_frost_legacy_mark(mark) {
            self.mark_row_dirty(effect.row);
        }
    }

    #[cfg(test)]
    fn put_char(&mut self, ch: char, track_idle_output: bool) {
        jterm_engine::native_terminal::NativeTerminal::write_frost(self, ch, track_idle_output);
    }

    fn apply_graphic_write(&mut self, operation: jterm_engine::graphic_write::GraphicWrite) {
        jterm_engine::native_terminal::NativeTerminal::graphic(self, operation);
    }
    fn apply_graphic_step(&mut self, effect: jterm_engine::graphic_write::GraphicStep) {
        use jterm_engine::graphic_write::GraphicStep;
        match effect {
            GraphicStep::Wrap => {
                #[cfg(test)]
                graphic_write_oracles::observe(self, "wrap");
                self.move_vertical(VerticalMotion::Wrap);
            }
            GraphicStep::ObserveIdle { columns, nonblank } => {
                #[cfg(test)]
                graphic_write_oracles::observe(self, "idle");
                self.note_idle_background_cells(columns.start, columns.end, nonblank);
            }
            GraphicStep::Composed(mutation) => {
                #[cfg(test)]
                graphic_write_oracles::observe(self, "compose");
                self.apply_content_mutation(mutation);
            }
            GraphicStep::Written { mutation, columns } => {
                #[cfg(test)]
                graphic_write_oracles::observe(self, "write");
                self.apply_content_mutation(mutation);
                self.mark_command_echo_extent(columns.start, columns.end);
            }
        }
    }

    #[cfg(test)]
    fn put_ascii_run(&mut self, bytes: &[u8]) {
        jterm_engine::native_terminal::NativeTerminal::ascii_frost(self, bytes);
    }
    fn apply_ascii_step(&mut self, effect: jterm_engine::ascii_write::NativeAsciiStep) {
        use jterm_engine::ascii_write::NativeAsciiStep;
        match effect {
            NativeAsciiStep::Wrap => {
                #[cfg(test)]
                ascii_batch_oracles::observe(self, "wrap");
                self.move_vertical(VerticalMotion::Wrap);
            }
            NativeAsciiStep::Written { mutation, columns } => {
                #[cfg(test)]
                ascii_batch_oracles::observe(self, "write");
                self.apply_content_mutation(mutation);
                self.mark_command_echo_extent(columns.start, columns.end);
            }
            NativeAsciiStep::ObserveIdle { columns, nonblank } => {
                #[cfg(test)]
                ascii_batch_oracles::observe(self, "idle");
                self.note_idle_background_cells(columns.start, columns.end, nonblank);
            }
            NativeAsciiStep::Graphic(write) => self.apply_graphic_write(write),
        }
    }

    fn create_blank_cell(&self) -> TerminalCell {
        self.vt.screen.create_blank_cell()
    }

    fn blank_line(&self, cols: usize) -> Vec<TerminalCell> {
        vec![self.create_blank_cell(); cols]
    }

    fn normalize_line_width(&self, mut line: Vec<TerminalCell>, cols: usize) -> Vec<TerminalCell> {
        match line.len().cmp(&cols) {
            std::cmp::Ordering::Equal => line,
            std::cmp::Ordering::Greater => {
                line.truncate(cols);
                line
            }
            std::cmp::Ordering::Less => {
                line.resize(cols, self.create_blank_cell());
                line
            }
        }
    }

    fn line_is_blank(&self, row: usize) -> bool {
        let blank = self.create_blank_cell();
        self.vt.screen.grid[row].iter().all(|cell| {
            cell.character == blank.character
                && cell.foreground == blank.foreground
                && cell.background == blank.background
                && cell.flags == blank.flags
                && cell.hyperlink_id.is_none()
        })
    }

    fn archive_visible_screen_to_scrollback(&mut self) {
        self.archive_visible_screen_to_scrollback_with_options(false, false);
    }

    fn visible_screen_snapshot(&self) -> Option<Vec<String>> {
        if self.vt.screen.grid.rows() == 0 {
            return None;
        }

        let first = (0..self.vt.screen.grid.rows()).find(|&row| !self.line_is_blank(row));
        let last = (0..self.vt.screen.grid.rows()).rfind(|&row| !self.line_is_blank(row));
        let (Some(first), Some(last)) = (first, last) else {
            return None;
        };

        Some(
            (first..=last)
                .map(|row| {
                    self.vt.screen.grid[row]
                        .iter()
                        .map(|cell| cell.character)
                        .collect()
                })
                .collect(),
        )
    }

    fn archive_primary_screen_unless_last_synced_snapshot(&mut self) {
        let Some(snapshot) = self.visible_screen_snapshot() else {
            return;
        };

        if snapshot == self.last_synced_primary_screen_snapshot {
            return;
        }

        self.archive_visible_screen_to_scrollback();
    }

    fn archive_visible_screen_to_scrollback_with_options(
        &mut self,
        allow_alt_buffer: bool,
        dedupe_snapshot: bool,
    ) -> usize {
        if self.inline_cli_owner_active() {
            return 0;
        }
        if (self.vt.screen.use_alt_buffer && !allow_alt_buffer) || self.vt.screen.grid.rows() == 0 {
            return 0;
        }

        let first = (0..self.vt.screen.grid.rows()).find(|&row| !self.line_is_blank(row));
        let last = (0..self.vt.screen.grid.rows()).rfind(|&row| !self.line_is_blank(row));
        let (Some(first), Some(last)) = (first, last) else {
            return 0;
        };

        if dedupe_snapshot {
            let snapshot = self.visible_screen_snapshot().unwrap_or_default();
            if snapshot == self.last_archived_screen_snapshot {
                return 0;
            }
            self.last_archived_screen_snapshot = snapshot;
        }

        let before = self.scrollback_pushes;
        let old_grid_base = self.scrollback.len();
        // Snapshot rows are copies, so live-grid endpoints must not inherit
        // the prefix-eviction shift used when real rows move into history.
        let selection = self.selection.take();
        for row in first..=last {
            let line = ScrollbackLine::compress_frost_legacy(
                &self.vt.screen.grid[row],
                self.vt.screen.grid.row_wrapped[row],
            );
            self.push_scrollback_compressed_with_options(line, allow_alt_buffer);
        }
        let appended = self.scrollback_pushes.wrapping_sub(before) as usize;
        self.selection = selection;
        let removed_prefix = old_grid_base
            .saturating_add(appended)
            .saturating_sub(self.scrollback.len());
        self.rebase_raw_selection_for_grid_base_change(
            old_grid_base,
            self.scrollback.len(),
            removed_prefix,
        );
        appended
    }

    /// One synchronized frame of a full-screen app, kept scrollable.
    ///
    /// The alternate screen is transient: a repaint is the *same* page redrawn,
    /// not new history. Recording every frame let an animated TUI (a spinner, an
    /// elapsed timer) append a whole screen 20+ times a second, which buried and
    /// then evicted the real history behind thousands of near-identical copies.
    /// So the alternate screen contributes at most one *provisional* snapshot,
    /// superseded by each following frame, and promoted to permanent history
    /// only when the app erases that screen. Content that genuinely scrolls off
    /// the top still reaches scrollback through the scroll-region path, so a TUI
    /// whose transcript scrolls stays fully scrollable.
    fn archive_alt_screen_frame(&mut self) {
        if self.inline_cli_owner_active() {
            return;
        }

        // A reader holding a scrolled-back viewport owns the history: never
        // rewrite it underneath them for a frame that is still on screen. The
        // snapshot stays provisional so returning to the bottom can still
        // supersede it — unless the app scrolled real rows in behind it, which
        // `retire_provisional_alt_snapshot` detects and refuses.
        if self.scroll_offset > 0 {
            return;
        }
        let Some(snapshot) = self.visible_screen_snapshot() else {
            return;
        };
        if snapshot == self.last_archived_screen_snapshot {
            return;
        }
        self.retire_provisional_alt_snapshot();
        let appended = self.archive_visible_screen_to_scrollback_with_options(true, true);
        self.provisional_alt_snapshot =
            (appended > 0).then_some((appended, self.scrollback_pushes));
    }

    /// Synchronized alternate-screen frames are copied into (and superseded
    /// within) scrollback without moving the live grid. Raw selection rows are
    /// absolute `scrollback + grid` coordinates, so a changing snapshot height
    /// must move live-grid anchors with the grid base. Codex does this on every
    /// repaint.
    fn rebase_raw_selection_for_grid_base_change(
        &mut self,
        old_base: usize,
        new_base: usize,
        removed_prefix: usize,
    ) {
        let Some(mut selection) = self.selection else {
            return;
        };
        for point in [&mut selection.anchor, &mut selection.active] {
            if point.0 < old_base {
                // A copied screen can evict old history; a retired snapshot
                // can remove its tail. Neither may retarget a lost endpoint.
                let Some(row) = point
                    .0
                    .checked_sub(removed_prefix)
                    .filter(|row| *row < new_base)
                else {
                    self.selection = None;
                    return;
                };
                point.0 = row;
            } else {
                point.0 = new_base.saturating_add(point.0 - old_base);
            }
        }
        self.selection = Some(selection);
    }

    fn rebase_raw_selection_after_prefix_trim(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        let Some(mut selection) = self.selection else {
            return;
        };
        match (
            selection.anchor.0.checked_sub(count),
            selection.active.0.checked_sub(count),
        ) {
            (Some(anchor), Some(active)) => {
                selection.anchor.0 = anchor;
                selection.active.0 = active;
                self.selection = Some(selection);
            }
            _ => self.selection = None,
        }
    }

    /// Drop the superseded snapshot. Exactly undoes the append that created it,
    /// which is sound only while those rows are still the scrollback tail — any
    /// row the app scrolled off since then is real history sitting behind them.
    fn retire_provisional_alt_snapshot(&mut self) {
        let Some((rows, pushes)) = self.provisional_alt_snapshot.take() else {
            return;
        };
        if pushes != self.scrollback_pushes || self.scroll_offset > 0 {
            return;
        }
        let rows = rows.min(self.scrollback.len());
        if rows == 0 {
            return;
        }
        let old_grid_base = self.scrollback.len();
        self.scrollback.truncate(old_grid_base - rows);
        self.rebase_raw_selection_for_grid_base_change(old_grid_base, self.scrollback.len(), 0);
        self.bump_history_revision();
    }

    fn push_scrollback_compressed(&mut self, line: ScrollbackLine) {
        self.push_scrollback_compressed_with_options(line, false);
    }

    fn push_scrollback_compressed_with_options(
        &mut self,
        line: ScrollbackLine,
        allow_alt_buffer: bool,
    ) {
        if self.vt.screen.use_alt_buffer && !allow_alt_buffer {
            return;
        }
        let old_history = self.scrollback.len();
        let mut trimmed = 0;
        let retained = self
            .scrollback
            .retain_latest(line, self.max_scrollback, |_| trimmed += 1);
        if retained && self.vt.screen.use_alt_buffer {
            self.kitty_graphics
                .on_alternate_history_appended(old_history);
        }
        self.on_scrollback_rows_trimmed(trimmed);
        self.scrollback_pushes = self.scrollback_pushes.wrapping_add(1);
        self.bump_history_revision();
        // Pin the viewport when the user is reading history: without this,
        // start_idx = scrollback.len() - scroll_offset - rows drifts by +1
        // for every new line, sliding the visible region toward the bottom.
        if self.scroll_offset > 0 {
            self.scroll_offset =
                (self.scroll_offset + usize::from(retained)).min(self.scrollback.len());
            self.visible_cells_cache = None;
        }
    }

    fn scroll_region_one(&mut self, direction: RegionDirection) {
        let top = self.vt.screen.scroll_region_top;
        let bottom = self.vt.screen.scroll_region_bottom;
        if top > bottom || bottom >= self.vt.screen.grid.rows() {
            return;
        }

        // Preserve the first row only on an upward shift from the first screen
        // row. Synchronized alternate content can be archived unless an inline
        // CLI owns the screen. The host keeps this admission policy.
        let allow_alt_scrollback = self.vt.screen.use_alt_buffer
            && self.vt.sync_output.active
            && !self.inline_cli_owner_active();
        let scrollback_line = (direction == RegionDirection::Up
            && top == 0
            && (!self.vt.screen.use_alt_buffer || allow_alt_scrollback))
            .then(|| {
                if self.native_rich_enabled {
                    self.vt.screen.archive_frost_rich_text_row(top)
                } else {
                    self.vt.screen.archive_frost_legacy_row(top)
                }
            });

        let Some(effect) = self.vt.screen.scroll_region_one(
            direction,
            top,
            bottom,
            false,
            RawRowId::allocate_process_unique,
        ) else {
            return;
        };
        self.mark_rows_dirty(effect.top, effect.bottom);

        if let Some(line) = scrollback_line {
            self.push_scrollback_compressed_with_options(line, allow_alt_scrollback);
            if !self.vt.screen.use_alt_buffer && bottom + 1 == self.vt.screen.grid.rows() {
                self.full_screen_scroll_revision = self.full_screen_scroll_revision.wrapping_add(1);
            }
        }
    }

    /// P3 优化：批量处理输入数据，只在处理完成后触发一次网格版本更新
    /// 相比多次 process_input，这个方法避免了多次网格版本递增
    pub(crate) fn watch_generation(&self) -> Option<u64> {
        self.watch_generation.filter(|_| self.is_command_running())
    }

    pub(crate) fn watch_batch(&self) -> WatchBatch {
        self.watch_batch
    }

    pub fn process_batch(&mut self, input: &[u8]) {
        self.watch_batch = WatchBatch {
            // A control prefix from an earlier read cannot certify a fresh C.
            // No extra byte storage, scanning or parser behavior is introduced.
            fragmented: matches!(
                self.vt.parser.pending_kind(),
                PendingKind::Escape
                    | PendingKind::Csi
                    | PendingKind::Charset
                    | PendingKind::String(StringKind::Osc)
            ),
            ..WatchBatch::default()
        };
        // Resize, an alternate-screen swap and the projection restore all park
        // the viewport at the bottom without going through the scroll helpers.
        self.settle_pending_saved_line_purge();
        self.grid_version = self.grid_version.wrapping_add(1);
        self.process_input(input);
    }

    #[inline]
    fn mark_row_dirty(&mut self, row: usize) {
        native_retraction::bump(self);
        if row < self.row_versions.len() {
            self.row_versions[row] = self.grid_version;
        }
    }

    #[inline]
    fn mark_rows_dirty(&mut self, start: usize, end: usize) {
        native_retraction::bump(self);
        #[cfg(test)]
        region_ops_oracles::observe_dirty(self, start, end);
        for row in start..=end.min(self.row_versions.len().saturating_sub(1)) {
            self.row_versions[row] = self.grid_version;
        }
    }

    pub fn take_osc52_clipboard_set(&mut self) -> Option<String> {
        self.osc52.take_set()
    }

    pub fn take_osc52_clipboard_query(&mut self) -> Option<&'static [u8]> {
        self.osc52.take_query()
    }

    pub fn respond_osc52_clipboard(&mut self, content: &str, terminator: &[u8]) {
        use base64::Engine;
        let encoded = base64::engine::general_purpose::STANDARD.encode(content.as_bytes());
        self.output_buffer.extend_from_slice(b"\x1b]52;c;");
        self.output_buffer.extend_from_slice(encoded.as_bytes());
        self.output_buffer.extend_from_slice(terminator);
    }

    /// Feed one APC-G payload to the graphics state and write back whatever the
    /// protocol responder produced. Replies go into `output_buffer`, the same
    /// path OSC color and OSC 52 clipboard queries answer through, so clients
    /// that address a command with `i=` (kitten icat) no longer wait for a
    /// timeout.
    fn handle_kitty_graphics_apc(&mut self, payload: &[u8]) {
        let screen = &self.vt.screen;
        let position = PlacementPosition {
            col: screen.cursor_col as u32,
            row: screen.cursor_row as u32,
            buffer_row: self.scrollback.len().saturating_add(screen.cursor_row),
            alternate_rows: screen.use_alt_buffer.then(|| {
                screen
                    .grid
                    .row_ids()
                    .get(screen.cursor_row..)
                    .unwrap_or_default()
            }),
        };
        if let Err(_error) = self
            .kitty_graphics
            .parse_graphics_payload_at_position(payload, position)
        {
            crate::debug_log!("[APC] Kitty graphics error: {}", _error);
        }
        self.note_chat_native_takeover();
        let responses = self.kitty_graphics.take_responses();
        if !responses.is_empty() {
            self.output_buffer.extend_from_slice(&responses);
        }
    }

    /// Publish even if a program never sends the end of its update.
    pub fn check_sync_output_timeout(&mut self, now: std::time::Instant) {
        if let Some(command) = self.vt.sync_output.timeout(now) {
            self.apply_sync_end(command);
        }
    }

    pub(crate) fn finish_synchronized_output(&mut self) {
        self.apply_sync_end(self.vt.sync_output.explicit_end());
    }
    fn apply_sync_end(&mut self, mut command: jterm_engine::synchronized_output::NativeSyncEnd) {
        use jterm_engine::synchronized_output::SyncEndEffect;
        while let Some(effect) = command.step(&mut self.vt.sync_output, &mut self.vt.protocol) {
            #[cfg(test)]
            sync_output_oracles::observe(self, effect);
            match effect {
                SyncEndEffect::Archive => {
                    if self.vt.screen.use_alt_buffer {
                        self.archive_alt_screen_frame();
                    } else {
                        self.last_synced_primary_screen_snapshot =
                            self.visible_screen_snapshot().unwrap_or_default();
                    }
                }
                SyncEndEffect::Dirty => {
                    self.mark_rows_dirty(0, self.vt.screen.grid.rows().saturating_sub(1))
                }
            }
        }
    }

    #[allow(dead_code)]
    pub fn is_focus_event_mode(&self) -> bool {
        self.vt.protocol.modes().contains(&1004)
    }

    #[allow(dead_code)]
    pub fn is_bracketed_paste_mode(&self) -> bool {
        self.vt.protocol.modes().contains(&2004)
    }

    /// Report only actual ownership edges; mode enable observes this same state.
    pub fn set_host_input_focused(&mut self, focused: bool) -> bool {
        if self.host_input_focused == focused {
            return false;
        }
        self.host_input_focused = focused;
        if focused {
            self.emit_focus_in();
        } else {
            self.emit_focus_out();
        }
        true
    }

    #[allow(dead_code)]
    pub fn emit_focus_in(&mut self) {
        if self.vt.protocol.modes().contains(&1004) {
            self.output_buffer.extend_from_slice(b"\x1b[I");
        }
    }

    #[allow(dead_code)]
    pub fn emit_focus_out(&mut self) {
        if self.vt.protocol.modes().contains(&1004) {
            self.output_buffer.extend_from_slice(b"\x1b[O");
        }
    }

    /// Feed one PTY read batch to the parser.
    ///
    /// The wrapper exists so the deferred zone rebase settles exactly once per
    /// batch no matter which of the parser's early returns the batch takes.
    /// Everything a caller can observe afterwards — projections, the block
    /// menu, prompt navigation, the session snapshot — reads zone anchors, so
    /// none of them may see the batch's trims unapplied.
    pub fn process_input(&mut self, input: &[u8]) {
        self.process_input_inner(input);
        self.settle_zone_row_trim();
        self.note_chat_native_takeover();
    }

    #[cfg(test)]
    fn apply_frost_state_command(
        &mut self,
        command: jterm_engine::frost_controls::FrostStateCommand,
    ) {
        jterm_engine::native_terminal::NativeTerminal::frost_control(self, command);
    }
    fn apply_frost_state_effect(&mut self, effect: jterm_engine::frost_controls::FrostStateEffect) {
        use jterm_engine::frost_controls::FrostStateEffect;
        #[cfg(test)]
        frost_control_oracles::observe(self, effect);
        match effect {
            FrostStateEffect::Vertical(motion) => self.move_vertical(motion),
            FrostStateEffect::HardReset => self.full_reset(),
            FrostStateEffect::AlignmentTest => self.decaln(),
            #[cfg(not(debug_assertions))]
            FrostStateEffect::CharsetNotice { .. } => {}
            #[cfg(debug_assertions)]
            FrostStateEffect::CharsetNotice {
                bank,
                designator,
                charset,
            } => {
                crate::debug_log!(
                    "[CHARSET] ESC {} designator={} (0x{:02x}) charset={:?}",
                    if bank == b'(' { '(' } else { ')' },
                    designator as char,
                    designator,
                    charset
                );
            }
        }
    }

    /// Enable stable-width native graphemes before any scalar output.
    #[cfg(test)]
    pub fn enable_native_grapheme_model(&mut self) -> bool {
        self.enable_native_grapheme_layout(NativeGraphemeLayout::StableWidth)
    }

    #[cfg_attr(not(any(test, feature = "native-grapheme-stable")), allow(dead_code))]
    pub(crate) fn enable_native_grapheme_layout(&mut self, layout: NativeGraphemeLayout) -> bool {
        if self.native_rich_enabled {
            return self
                .native_rich
                .as_ref()
                .is_some_and(|state| state.layout == layout);
        }
        if !self.scrollback.is_empty()
            || self.vt.screen.last_printed_char.is_some()
            || self.vt.parser.retained_bytes() != 0
        {
            return false;
        }
        let Some(scope) = jterm_engine::native_graphemes::NativeGraphemeInput::fresh_scope() else {
            return false;
        };
        if layout == NativeGraphemeLayout::InRowRetraction && !native_retraction::begin(self) {
            return false;
        }
        self.native_rich = Some(Box::new(NativeRichState {
            input: if layout == NativeGraphemeLayout::InRowRetraction {
                NativeRichInput::Retraction(Default::default())
            } else {
                NativeRichInput::Legacy(Default::default())
            },
            pending_refusal: None,
            pending_error: None,
            scope,
            report: Default::default(),
            layout,
        }));
        self.native_wrap_growth_enabled = layout == NativeGraphemeLayout::ReversibleWrap;
        self.native_rich_enabled = true;
        true
    }
    /// Bounded source-row copy, independent of the unchanged UI selection path.
    #[cfg(test)]
    pub fn native_grapheme_copy_columns(
        &self,
        absolute: usize,
        columns: std::ops::Range<usize>,
        max_bytes: usize,
    ) -> Result<String, jterm_engine::native_rich_text::CopyError> {
        use jterm_engine::native_rich_text::CopyError;
        if !self.native_rich_enabled {
            return Err(CopyError::MissingRow);
        }
        if absolute < self.scrollback.len() {
            NativeRichRow::retained(&self.scrollback[absolute], 16384)?
                .copy_columns(columns, max_bytes.min(1024 * 1024))
        } else {
            NativeRichRow::live(
                &self.vt.screen.grid,
                absolute - self.scrollback.len(),
                16384,
            )?
            .copy_columns(columns, max_bytes.min(1024 * 1024))
        }
    }

    fn process_input_inner(&mut self, input: &[u8]) {
        use jterm_engine::native_terminal::NativeTerminal;

        let stream_start = self.shell_marker_clock.begin_feed(input.len());
        if let Some(mut state) = self.native_rich.take() {
            let report = match state.layout {
                NativeGraphemeLayout::InRowRetraction => {
                    let NativeRichInput::Retraction(retraction) = &mut state.input else {
                        unreachable!("private profile/input invariant")
                    };
                    let report = jterm_engine::frost_retraction::feed(
                        &mut native_retraction::Adapter(self),
                        input,
                        stream_start,
                        retraction,
                        &mut state.scope,
                    );
                    if state.pending_refusal.is_none() {
                        state.pending_refusal = report.first_refusal;
                    }
                    if state.pending_error.is_none() {
                        state.pending_error = report.first_error;
                    }
                    jterm_engine::native_graphemes::FeedReport {
                        unsupported: report.unsupported,
                        needs_placement: report.refused,
                        scope_exhausted: report.scope_exhausted,
                    }
                }
                NativeGraphemeLayout::StableWidth => {
                    let NativeRichInput::Legacy(legacy) = &mut state.input else {
                        unreachable!("private profile/input invariant")
                    };
                    NativeTerminal::feed_frost_graphemes(
                        self,
                        input,
                        stream_start,
                        legacy,
                        &mut state.scope,
                    )
                }
                NativeGraphemeLayout::InRowGrowth => {
                    let NativeRichInput::Legacy(legacy) = &mut state.input else {
                        unreachable!("private profile/input invariant")
                    };
                    NativeTerminal::feed_frost_graphemes_in_row_growth(
                        self,
                        input,
                        stream_start,
                        legacy,
                        &mut state.scope,
                    )
                }
                NativeGraphemeLayout::ReversibleWidth => {
                    let NativeRichInput::Legacy(legacy) = &mut state.input else {
                        unreachable!("private profile/input invariant")
                    };
                    NativeTerminal::feed_frost_graphemes_reversible_in_row(
                        self,
                        input,
                        stream_start,
                        legacy,
                        &mut state.scope,
                    )
                }
                NativeGraphemeLayout::ReversibleWrap => {
                    let NativeRichInput::Legacy(legacy) = &mut state.input else {
                        unreachable!("private profile/input invariant")
                    };
                    NativeTerminal::feed_frost_graphemes_reversible_with_wrap(
                        self,
                        input,
                        stream_start,
                        legacy,
                        &mut state.scope,
                    )
                }
            };
            state.report.unsupported = state.report.unsupported.saturating_add(report.unsupported);
            state.report.needs_placement = state
                .report
                .needs_placement
                .saturating_add(report.needs_placement);
            state.report.scope_exhausted |= report.scope_exhausted;
            self.native_rich = Some(state);
        } else {
            NativeTerminal::feed_frost(self, input, stream_start);
        }
    }

    #[cfg(test)]
    fn handle_escape_sequence(
        &mut self,
        params: &[u16],
        raw_params: &[u8],
        cmd: char,
        private_prefix: Option<u8>,
        intermediates: &[u8],
    ) {
        jterm_engine::frost_csi::execute(
            self,
            params,
            raw_params,
            cmd,
            private_prefix,
            intermediates,
        );
    }

    /// DECALN (ESC # 8): fill the entire screen with 'E', used for alignment tests.
    fn decaln(&mut self) {
        self.invalidate_live_output_provenance();
        self.vt.screen.frost_legacy_alignment_test();
        self.mark_rows_dirty(0, self.vt.screen.grid.rows().saturating_sub(1));
    }

    /// RIS (ESC c): reset the terminal to its initial state.
    fn full_reset(&mut self) {
        native_retraction::reset(self);
        use jterm_engine::synchronized_output::{SyncProfile, SynchronizedOutput};

        self.retire_native_wheel();
        self.projection_scroll_guard.revoke();
        self.watch_batch.boundary = true;
        self.watch_batch.interrupted = true;
        if self.vt.screen.use_alt_buffer {
            self.apply_alternate_mode(1049, false);
        }
        self.record_reset_interrupted_agent_command();
        jterm_engine::native_reset::reset_frost_attributes(
            &mut self.vt.screen,
            &mut self.vt.protocol,
        );
        self.global_bg = Color::Default;
        self.scroll_offset = 0;
        // xterm RIS also discards saved lines and resets cursor style, dynamic
        // colors, keyboard-protocol state, selection, and any open hyperlink.
        if !self.scrollback.is_empty() {
            self.bump_history_revision();
        }
        self.scrollback.clear();
        self.pending_saved_line_purge = 0;
        self.projected_saved_lines_held = false;
        self.provisional_alt_snapshot = None;
        if self
            .command_zones
            .iter()
            .any(|zone| zone.output_source.is_some())
        {
            self.mark_completed_history_changed();
        }
        self.command_zones.clear();
        self.pending_zone_row_trim = 0;
        self.finished_output_provenance.clear();
        self.finished_output_owners.clear();
        // RIS already changes the history/grid/provenance cache keys. Preserve
        // its existing cache lifetime; content edits and replacements clear it.
        self.captured_output_bytes = 0;
        // RIS destroys the rows the undo stash points at; it cannot rebuild
        // blocks whose text is gone.
        self.cleared_blocks = None;
        self.current_zone_state = ZoneState::default();
        self.inline_cli_command_scope = None;
        self.inline_cli_launch_floor = self.inline_cli_launch_floor.map(|_| 0);
        self.chat_native_takeover = false;
        self.current_command_start_col = None;
        self.current_command_extent_row = None;
        self.current_output_start_col = None;
        self.current_output_start_row_id = None;
        self.current_output_extent_row = None;
        self.current_output_extent_col = None;
        self.current_output_extent_row_id = None;
        self.agent_prompt_input_tainted = false;
        self.prompt_submission_pending = false;
        self.prompt_cancel_pending = false;
        self.idle_prompt_input_dirty = false;
        self.pending_prompt_typeahead = false;
        self.idle_background_output = None;
        self.armed_agent_execution = None;
        self.active_agent_execution = None;
        self.current_command_text = None;
        self.current_command_exact = false;
        self.current_command_id = None;
        self.current_command_start_id = None;
        self.current_command_start_lifecycle = None;
        self.running_output_source = None;
        self.current_command_started_at = None;
        self.last_archived_screen_snapshot.clear();
        self.last_synced_primary_screen_snapshot.clear();
        jterm_engine::native_reset::reset_frost_protocol_and_cursor(
            &mut self.vt.screen,
            &mut self.vt.protocol,
        );
        self.colors.reset_dynamic();
        self.clear_text_selection();
        self.osc8.clear();
        // RIS resets the graphics namespace with the text screen: neither a
        // visible placement nor a half-finished upload may survive it. The
        // parser-side state of an in-flight transfer goes with it.
        self.kitty_graphics.clear();
        self.vt.parser.reset();
        self.clear_screen();
        // Keep the reset's scrollback handling above, then retire both the
        // publication hold and its deadline before publishing subsequent text.
        self.vt.sync_output = SynchronizedOutput::new(SyncProfile::FrostLegacy);
    }

    fn clear_screen(&mut self) {
        self.clear_screen_no_home();
        self.vt.screen.cursor_row = 0;
        self.vt.screen.cursor_col = 0;
        self.vt.screen.pending_wrap = false;
    }

    /// Erase the whole screen WITHOUT moving the cursor (ED / CSI 2 J).
    fn clear_screen_no_home(&mut self) {
        self.inline_cli_screen_erased();
        if self.vt.sync_output.active {
            if self.vt.screen.use_alt_buffer {
                // The alternate screen holds no document, only the screen the
                // app is currently painting, so an erase here is part of a
                // repaint rather than history being destroyed. Treat it as one
                // more frame: promoting it would let a clear-every-frame TUI
                // make every repaint permanent, which is the flood again.
                self.archive_alt_screen_frame();
            } else {
                self.archive_primary_screen_unless_last_synced_snapshot();
            }
        } else {
            self.archive_visible_screen_to_scrollback();
        }
        self.invalidate_live_output_provenance();
        let blank = self.create_blank_cell();
        self.vt.screen.grid.fill_cells(blank);
        self.mark_rows_dirty(0, self.vt.screen.grid.rows().saturating_sub(1));
    }

    fn apply_mode_effect(&mut self, effect: jterm_engine::mode_mutation::NativeModeEffect) {
        use jterm_engine::mode_mutation::NativeModeEffect;
        match effect {
            NativeModeEffect::None => {}
            NativeModeEffect::Reply(bytes) => self.output_buffer.extend_from_slice(bytes),
            NativeModeEffect::RevokePasteGrant => {
                unreachable!("Frost's legacy mode has no Ember grant")
            }
            NativeModeEffect::MouseReportingChanged => {
                self.projection_scroll_guard.revoke();
                self.retire_native_wheel();
            }
            NativeModeEffect::AlternateScreen { mode, enabled } => {
                if self.apply_alternate_mode(mode, enabled) {
                    self.retire_native_wheel();
                }
            }
            NativeModeEffect::SynchronizedOutput { enabled } => {
                if enabled {
                    self.vt
                        .sync_output
                        .begin_native(&mut self.vt.protocol, std::time::Instant::now);
                } else {
                    self.finish_synchronized_output();
                }
            }
        }
    }
    fn apply_alternate_mode(&mut self, mode: u16, enabled: bool) -> bool {
        // Recorded pre-migration host fixtures replay their original DEC policy.
        #[cfg(test)]
        if self.replay_legacy_alternate {
            let before = self.vt.screen.use_alt_buffer;
            if enabled {
                self.enter_alternate_screen(mode);
            } else {
                self.leave_alternate_screen(mode);
            }
            return before != self.vt.screen.use_alt_buffer;
        }
        jterm_engine::native_alternate::apply_frost_mode(self, mode, enabled)
    }

    #[cfg(test)]
    fn enter_alternate_screen(&mut self, mode: u16) {
        jterm_engine::native_alternate::enter_frost(self, mode);
    }

    #[cfg(test)]
    fn leave_alternate_screen(&mut self, mode: u16) {
        jterm_engine::native_alternate::leave_frost(self, mode);
    }

    /// Number of lines currently retained in scrollback (above the live grid).
    /// This is the maximum value `scroll_offset` may take.
    pub fn scrollback_len(&self) -> usize {
        self.scrollback.len()
    }

    pub(crate) fn scroll_history(&self) -> crate::relative_scroll_admission::History {
        crate::relative_scroll_admission::History {
            len: self.scrollback.len(),
            pushes: self.scrollback_pushes,
            revision: self.history_revision,
            full_scrolls: self.full_screen_scroll_revision,
        }
    }

    /// Iterate over the complete searchable buffer in absolute row order.
    /// Plain history rows are borrowed as text (no cell materialization),
    /// encoded history rows are decompressed lazily, and live-grid rows stay
    /// borrowed — a full-buffer search no longer rebuilds every row.
    #[cfg(test)]
    pub fn search_lines(&self) -> impl Iterator<Item = SearchLine<'_>> + '_ {
        self.scrollback.iter().map(search_history_row).chain(
            self.vt
                .screen
                .grid
                .iter()
                .map(|row| SearchLine::Cells(Cow::Borrowed(row))),
        )
    }

    /// Admit one newest-first row before decoding it. The pinned engine
    /// accounts for annotations separately from both the row and its scalar
    /// payload, even for inline clusters. Ordinary logs skip per-column
    /// probes. Extra storage alone (e.g. reflow geometry) proves nothing.
    fn find_row_cost(&self, absolute: usize) -> (usize, bool) {
        use jterm_engine::retained_history::RetainedRow;
        use jterm_engine::ScrollbackContent;
        if let Some(line) = self.scrollback.get(absolute) {
            let cells = line.columns().saturating_mul(4);
            let (ordinary, payload) = match line.content() {
                ScrollbackContent::Plain(text, _) => (text.len(), text.len()),
                ScrollbackContent::Encoded(data) => (cells, data.len()),
            };
            if !self.native_rich_enabled {
                return (ordinary, false);
            }
            let header = std::mem::size_of::<ScrollbackLine>();
            let extra_storage = line.retained_bytes().saturating_sub(header + payload);
            if extra_storage == 0 {
                return (ordinary, false);
            }
            // Dense CJK rows also own a wide-cell index. If it is larger
            // than the entire header, it cannot be inline. Deduct only
            // these proven external bytes, never a guessed capacity.
            let geometry = std::mem::size_of_val(line.reflow_wide_continuations());
            if geometry > header && extra_storage <= geometry {
                return (ordinary, false);
            }
            let extra: usize = (0..line.reflow_content_len())
                .filter_map(|col| NativeRichRow::retained_cluster(line, col))
                .map(str::len)
                .sum();
            if extra == 0 {
                (ordinary, false)
            } else {
                (cells.saturating_add(extra), true)
            }
        } else {
            let grid = &self.vt.screen.grid;
            let row = absolute - self.scrollback.len();
            let cells = grid.row_len().saturating_mul(4);
            let extra = if self.native_rich_enabled {
                (0..grid.row_len())
                    .filter_map(|col| NativeRichRow::live_cluster(grid, row, col))
                    .map(str::len)
                    .sum()
            } else {
                0
            };
            (cells.saturating_add(extra), extra > 0)
        }
    }

    #[cfg(test)]
    pub(crate) fn retained_find_window(
        &self,
        max_rows: usize,
        max_bytes: usize,
    ) -> RetainedFindWindow {
        let mut window = self.retained_find_scope(max_rows);
        self.retained_find_rows(&mut window, max_bytes)
            .for_each(drop);
        window
    }

    pub(crate) fn retained_find_scope(&self, max_rows: usize) -> RetainedFindWindow {
        // Fullscreen applications own only their live grid. Keep absolute
        // coordinates for paint/reveal, but exclude inaccessible history
        // from both the scan and the coverage denominator.
        let live = self.vt.screen.grid.rows();
        let end = self.scrollback.len().saturating_add(live);
        let total_rows = if self.is_alt_buffer_active() {
            live
        } else {
            end
        };
        RetainedFindWindow {
            start: end - total_rows.min(max_rows),
            end,
            total_rows,
            source_bytes_upper: 0,
            rows_visited: 0,
        }
    }

    /// Only inspect as many rows as the matcher actually requests. The row
    /// cap sets the initial candidate range. Stop at the first row that
    /// exceeds the remaining byte budget, keeping a contiguous suffix.
    fn retained_find_rows<'a>(
        &'a self,
        window: &'a mut RetainedFindWindow,
        max_bytes: usize,
    ) -> impl Iterator<Item = (usize, bool)> + 'a {
        (window.start..window.end).rev().map_while(move |absolute| {
            let (cost, rich) = self.find_row_cost(absolute);
            if cost > max_bytes.saturating_sub(window.source_bytes_upper) {
                window.start = absolute + 1;
                return None;
            }
            window.source_bytes_upper += cost;
            window.rows_visited += 1;
            Some((absolute, rich))
        })
    }

    pub(crate) fn retained_find_lines<'a>(
        &'a self,
        window: &'a mut RetainedFindWindow,
        max_bytes: usize,
    ) -> impl Iterator<Item = FindLine<'a>> + 'a {
        self.retained_find_rows(window, max_bytes)
            .map(move |(absolute, rich)| {
                if rich {
                    #[cfg(test)]
                    FIND_SOURCE_ROWS.with(|count| count.set(count.get() + 1));
                    // The row budget already includes all cells and cluster text.
                    let row = if let Some(line) = self.scrollback.get(absolute) {
                        NativeRichRow::retained(line, line.columns())
                    } else {
                        let grid = &self.vt.screen.grid;
                        NativeRichRow::live(grid, absolute - self.scrollback.len(), grid.row_len())
                    };
                    FindLine::Rich(row.expect("admitted find row in immutable window"))
                } else if absolute < self.scrollback.len() {
                    FindLine::Scalar(search_history_row(&self.scrollback[absolute]))
                } else {
                    #[cfg(test)]
                    FIND_SOURCE_ROWS.with(|count| count.set(count.get() + 1));
                    FindLine::Scalar(SearchLine::Cells(Cow::Borrowed(
                        &self.vt.screen.grid[absolute - self.scrollback.len()],
                    )))
                }
            })
    }

    /// Absolute buffer row represented by viewport row zero.
    pub fn viewport_absolute_start(&self) -> usize {
        self.scrollback.len().saturating_sub(self.scroll_offset)
    }

    /// Freeze text using every visible span's exact source, including rows
    /// merged away by lazy reflow. No whole-history index/search is needed.
    fn freeze_native_clusters(
        &self,
        provenance: &ProjectedProvenance,
        cells: RowView<'_>,
    ) -> std::sync::Arc<BTreeMap<(usize, usize), std::sync::Arc<str>>> {
        let mut texts = BTreeMap::new();
        if self.native_rich_enabled {
            for span in &provenance.origin_spans {
                let Some(view_row) = cells.get(span.view_row) else {
                    continue;
                };
                if !span.raw_row.is_tracked()
                    || span.view_col_start >= span.view_col_end
                    || span.view_col_end > view_row.len()
                {
                    continue;
                }
                let Some((source_id, source_columns)) =
                    self.retained_raw_row(span.raw_absolute_row)
                else {
                    continue;
                };
                if source_id != span.raw_row {
                    continue;
                }
                let width = span.view_col_end - span.view_col_start;
                let Some(source_end) = span.raw_col_start.checked_add(width) else {
                    continue;
                };
                if source_end > source_columns {
                    continue;
                }
                for offset in 0..width {
                    if let Some(cluster) = native_copy_cluster(
                        &self.scrollback,
                        &self.vt.screen.grid,
                        span.raw_absolute_row,
                        span.raw_col_start + offset,
                    ) {
                        texts.insert(
                            (span.view_row, span.view_col_start + offset),
                            std::sync::Arc::from(cluster),
                        );
                    }
                }
            }
        }
        std::sync::Arc::new(texts)
    }

    /// Stable identity of one currently retained absolute buffer row.
    pub fn raw_row_id_at_absolute(&self, absolute_row: usize) -> Option<RawRowId> {
        if absolute_row < self.scrollback.len() {
            self.scrollback
                .get(absolute_row)
                .map(ScrollbackLine::raw_row_id)
                .filter(|row| row.is_tracked())
        } else {
            self.vt
                .screen
                .grid
                .raw_row_id(absolute_row - self.scrollback.len())
                .filter(|row| row.is_tracked())
        }
    }

    pub fn kitty_placement_row(&self, placement: &KittyPlacement) -> Option<usize> {
        let screen = &self.vt.screen;
        if !placement.is_on_screen(screen.use_alt_buffer) {
            return None;
        }
        match placement.alternate_rows() {
            Some(anchor) => self
                .scrollback
                .len()
                .checked_add(alternate_anchor_row(screen.grid.row_ids(), anchor)?),
            None => Some(placement.buffer_row),
        }
    }

    pub fn has_active_kitty_placements(&self) -> bool {
        self.kitty_graphics
            .placements_on(self.vt.screen.use_alt_buffer)
            .any(|placement| self.kitty_placement_row(placement).is_some())
    }

    pub fn kitty_alternate_rows(&self) -> Option<&[RawRowId]> {
        let screen = &self.vt.screen;
        screen.use_alt_buffer.then(|| screen.grid.row_ids())
    }

    /// Stable identity of one currently retained absolute buffer cell.
    pub fn raw_cell_origin_at_absolute(
        &self,
        absolute_row: usize,
        col: usize,
    ) -> Option<RawCellOrigin> {
        let width = if absolute_row < self.scrollback.len() {
            self.scrollback.get(absolute_row)?.columns()
        } else {
            self.vt.screen.grid.cols()
        };
        if col >= width {
            return None;
        }
        Some(RawCellOrigin {
            row: self.raw_row_id_at_absolute(absolute_row)?,
            col,
        })
    }

    /// Scroll just enough to reveal an absolute (`scrollback + grid`) row,
    /// centering historical matches when possible.
    pub fn reveal_buffer_row(&mut self, row: usize) {
        let history = self.scrollback.len();
        let rows = self.vt.screen.grid.rows().max(1);
        if row >= history + self.vt.screen.grid.rows() {
            return;
        }
        let start = self.viewport_absolute_start();
        if row >= start && row < start.saturating_add(rows) {
            return;
        }
        let desired_start = row.saturating_sub(rows / 2).min(history);
        self.set_scroll_offset(history.saturating_sub(desired_start));
    }

    /// Set the absolute scrollback offset (0 = live view at bottom), clamped.
    /// Alternate-screen applications own their viewport; primary history is
    /// never exposed through their host scrollbar.
    pub fn set_scroll_offset(&mut self, offset: usize) {
        if self.vt.screen.use_alt_buffer {
            self.scroll_offset = 0;
            return;
        }
        self.scroll_offset = offset.min(self.scrollback.len());
        self.settle_pending_saved_line_purge();
    }

    /// Known direct/configured/managed CLI launches are armed before ingest.
    pub fn set_inline_cli_launch(&mut self, enabled: bool) {
        self.projection_scroll_guard.revoke();
        self.inline_cli_launch_floor = (enabled
            && std::env::var_os("JTERM_AGENT_SCROLLBACK").as_deref()
                != Some(std::ffi::OsStr::new("0")))
        .then_some(self.scrollback.len());
    }

    fn inline_cli_owner_floor(&self) -> Option<usize> {
        if matches!(self.current_zone_state, ZoneState::OutputStarted(..)) {
            return self
                .inline_cli_command_scope
                .filter(|(generation, _)| Some(*generation) == self.watch_generation)
                .map(|(_, floor)| floor);
        }
        self.inline_cli_launch_floor
    }

    pub(crate) fn inline_cli_owner_active(&self) -> bool {
        self.inline_cli_owner_floor().is_some()
    }

    pub fn inline_cli_scope_floor(&self) -> Option<usize> {
        (!self.vt.screen.use_alt_buffer)
            .then(|| self.inline_cli_owner_floor())
            .flatten()
    }

    pub(crate) fn inline_text_scope(&self) -> Option<(usize, Option<u64>)> {
        self.inline_cli_scope_floor().map(|floor| {
            (
                floor,
                self.inline_cli_command_scope.map(|(sequence, _)| sequence),
            )
        })
    }

    fn inline_cli_screen_erased(&mut self) {
        if self.inline_cli_scope_floor().is_none() {
            return;
        }
        if let Some((_, floor)) = &mut self.inline_cli_command_scope {
            *floor = (*floor).min(self.scrollback.len());
        }
        if let Some(floor) = &mut self.inline_cli_launch_floor {
            *floor = (*floor).min(self.scrollback.len());
        }
    }

    fn inline_cli_projection_policy(&self) -> Option<ProjectionPolicy> {
        self.inline_cli_scope_floor()
            .map(ProjectionPolicy::scoped_identity)
    }

    pub fn set_max_scrollback(&mut self, max_scrollback: usize) {
        self.max_scrollback = max_scrollback.max(1);

        let trimmed = self.scrollback.trim_oldest(self.max_scrollback);
        self.on_scrollback_rows_trimmed(trimmed);
        self.settle_zone_row_trim();

        self.scroll_offset = self.scroll_offset.min(self.scrollback.len());
    }

    pub fn set_disable_alt_screen(&mut self, disable_alt_screen: bool) {
        // Turning the option on while an application is already in the alternate
        // buffer must first restore the primary buffer. The option only blocks
        // future *entries*; exit sequences are always honored.
        if disable_alt_screen && !self.disable_alt_screen && self.vt.screen.use_alt_buffer {
            self.apply_alternate_mode(1049, false);
        }
        self.disable_alt_screen = disable_alt_screen;
    }

    pub fn set_viewport_pixel_size(&mut self, width: u32, height: u32) {
        if self.pixel_mouse_mode()
            && (self.viewport_pixel_width, self.viewport_pixel_height) != (width, height)
        {
            self.retire_native_wheel();
        }
        self.viewport_pixel_width = width;
        self.viewport_pixel_height = height;
    }

    fn cursor_enabled(&self) -> bool {
        // DEC mode 25 is independent of how a host viewport is scrolled.
        self.vt.protocol.modes().contains(&25)
    }

    pub fn is_cursor_visible(&self) -> bool {
        // While viewing native scrollback we intentionally hide the live
        // cursor, because that viewport no longer tracks the active prompt.
        self.cursor_enabled() && self.scroll_offset == 0
    }

    /// Visibility for a raw cursor already resolved into a projected viewport.
    pub fn is_mapped_cursor_visible(&self, projection: &ProjectedViewport, mapped: bool) -> bool {
        if !self.projection_interaction_allowed(projection) {
            return false;
        }

        let visible = if projection.mode() == ProjectionMode::Transformed
            && !projection.chat_rows().is_empty()
        {
            // A fixed Chat composer can contain the live cursor while history
            // remains parked in native scrollback across a D-only interval.
            // The exact raw mapping, not that parked offset, decides visibility.
            self.cursor_enabled()
        } else {
            self.is_cursor_visible()
        };
        visible && mapped
    }

    /// Publish a sub-row reader immediately, before another PTY batch can
    /// arrive. Such movement need not rebuild or repaint a whole-row viewport.
    pub fn hold_saved_lines_for_reading(&mut self) {
        if !self.vt.screen.use_alt_buffer {
            self.projected_saved_lines_held = true;
        }
    }

    pub fn scroll_to_bottom(&mut self) {
        if !self.vt.screen.use_alt_buffer {
            self.projected_saved_lines_held = false;
        }
        self.scroll_offset = 0;
        self.settle_pending_saved_line_purge();
    }

    pub fn get_mouse_report(&self, button: u8, col: usize, row: usize) -> Option<Vec<u8>> {
        self.vt.protocol.modes().get_mouse_report(button, col, row)
    }

    pub fn get_mouse_release_report(&self, button: u8, col: usize, row: usize) -> Option<Vec<u8>> {
        self.vt
            .protocol
            .modes()
            .get_mouse_release_report(button, col, row)
    }

    pub fn enable_pixel_mouse(&mut self) {
        self.vt.protocol.modes_mut().enable_pixel_mouse();
    }

    pub fn pixel_mouse_mode(&self) -> bool {
        self.vt.protocol.modes().contains(&1016)
    }

    /// Inline agent transcripts are a native reading surface even if the
    /// agent enables mouse reporting for its own TUI.
    pub fn application_owns_pointer(&self) -> bool {
        self.is_mouse_enabled() && self.inline_cli_scope_floor().is_none()
    }

    pub fn native_wheel_generation(&self) -> Option<u64> {
        self.native_wheel_generation
    }

    fn retire_native_wheel(&mut self) {
        self.native_wheel_generation = self
            .native_wheel_generation
            .and_then(|value| value.checked_add(1));
    }

    /// Explicit DECSET 1007; construction and terminal reset default to off.
    pub fn is_alternate_scroll(&self) -> bool {
        self.vt.protocol.modes().contains(&1007)
    }

    pub fn is_mouse_enabled(&self) -> bool {
        self.vt.protocol.modes().is_mouse_enabled()
    }

    pub fn reports_cell_hover(&self) -> bool {
        self.application_owns_pointer()
            && !self.pixel_mouse_mode()
            && self.vt.protocol.modes().should_report_mouse_motion(false)
    }

    /// True when the app requested button-drag (1002) or any-motion (1003) reporting.
    pub fn is_mouse_motion_enabled(&self) -> bool {
        self.vt.protocol.modes().should_report_mouse_motion(true)
    }

    /// Public view of the alt-screen mode switch; block-mode chrome (and
    /// tests) read it — a full-screen app owns the whole grid.
    pub fn is_alt_buffer_active(&self) -> bool {
        self.vt.screen.use_alt_buffer
    }

    pub fn is_bracketed_paste_enabled(&self) -> bool {
        self.vt.protocol.modes().contains(&2004)
    }

    pub fn is_application_cursor_keys(&self) -> bool {
        self.vt.protocol.modes().contains(&1)
    }

    /// How much of the shell's work this terminal can actually see.
    fn shell_phase(&self) -> click_cursor::ShellPhase {
        match self.current_zone_state {
            ZoneState::CommandStarted(_, _) => click_cursor::ShellPhase::Editing,
            ZoneState::OutputStarted(_, _, _) => click_cursor::ShellPhase::Running,
            // A shell without OSC 133 integration never leaves `Idle`. Staying
            // `Unknown` keeps the feature working under plain bash.
            ZoneState::Idle | ZoneState::PromptStarted(_) => click_cursor::ShellPhase::Unknown,
        }
    }

    /// The cells a click is allowed to travel over: the whole soft-wrapped
    /// logical line the cursor sits on, ending one past its last character.
    ///
    /// The prompt is inside this span. That is deliberate — clicking it means
    /// "go to the start of the line", and a line editor ignores the extra
    /// `Left`s once the buffer start is reached. The *end* is what has to be
    /// exact: a `Right` past the buffer end is what accepts jsh's inline
    /// suggestion.
    fn editable_span(&self) -> Option<click_cursor::InputSpan> {
        let rows = self.vt.screen.grid.rows();
        let cols = self.vt.screen.grid.cols();
        if rows == 0 || cols == 0 {
            return None;
        }

        let cursor_row = self.vt.screen.cursor_row.min(rows - 1);
        let mut first = cursor_row;
        while first > 0 && self.vt.screen.grid.row_wrapped[first - 1] {
            first -= 1;
        }
        let mut last = cursor_row;
        while last + 1 < rows && self.vt.screen.grid.row_wrapped[last] {
            last += 1;
        }

        let occupied = |row: usize, col: usize| {
            let cell = self.vt.screen.grid.get(row, col);
            // A wide character's continuation cell holds a blank but is
            // still occupied, so trailing CJK must not be trimmed away.
            cell.flags.wide_continuation() || !matches!(cell.character, ' ' | '\0' | '\u{a0}')
        };
        // One past the last occupied cell, looking only at columns before
        // `col_bound` on `row_bound` itself.
        let scan_back = |row_bound: usize, col_bound: usize| {
            let mut end = click_cursor::Cell::new(first as i64, 0);
            'scan: for row in (first..=row_bound).rev() {
                let cols_here = if row == row_bound { col_bound } else { cols };
                for col in (0..cols_here).rev() {
                    if occupied(row, col) {
                        end = click_cursor::Cell::new(row as i64, col as i64 + 1);
                        break 'scan;
                    }
                }
            }
            end
        };
        let mut end = scan_back(last, cols);

        // A right-aligned decoration — jsh and fish paint the previous
        // command's duration flush with the right edge of the input row — is
        // on the row but not in the buffer. Its shape gives it away: a
        // trailing run that reaches the right edge, parted from everything
        // before it by a wide blank gap, entirely right of the cursor. Clip
        // it, or a click in the gap overshoots the buffer end — and past-end
        // `Right`s are how jsh accepts an inline suggestion, even one that is
        // not on screen at the moment.
        if end.col + 1 >= cols as i64 && end.col > 0 {
            let end_row = end.row as usize;
            let mut run_start = end.col as usize;
            while run_start > 0 && occupied(end_row, run_start - 1) {
                run_start -= 1;
            }
            let mut gap_start = run_start;
            while gap_start > 0 && !occupied(end_row, gap_start - 1) {
                gap_start -= 1;
            }
            if run_start - gap_start >= 3
                && (end_row as i64, run_start as i64)
                    > (cursor_row as i64, self.vt.screen.cursor_col as i64)
            {
                end = scan_back(end_row, gap_start);
            }
        }

        // Trailing spaces the user typed are part of the buffer even though the
        // scan above cannot tell them from padding, so never place the end
        // before where the shell has its cursor.
        let cursor = click_cursor::Cell::new(cursor_row as i64, self.vt.screen.cursor_col as i64);
        if (end.row, end.col) < (cursor.row, cursor.col) {
            end = cursor;
        }

        // A fish-style shell paints its inline suggestion past the cursor and
        // then parks the cursor back at the end of what was typed. Those cells
        // are a preview, not buffer — the backwards scan above cannot tell them
        // from typed text, and every `Right` spent on them is the shell
        // *accepting* the suggestion. Cut the span at the first one.
        if let Some(ghost) = self.inline_suggestion_start(cursor, end) {
            end = ghost;
        }

        Some(click_cursor::InputSpan {
            start: click_cursor::Cell::new(first as i64, 0),
            end,
        })
    }

    /// Where inline-suggestion ("ghost") text begins between `from` and `end`,
    /// if it begins at all.
    ///
    /// The scan runs forward from the cursor because that is where a suggestion
    /// starts: shells only offer one when the caret is at the end of the
    /// buffer, so the first suggestion-styled cell at or after the cursor is
    /// where the real input stops.
    fn inline_suggestion_start(
        &self,
        from: click_cursor::Cell,
        end: click_cursor::Cell,
    ) -> Option<click_cursor::Cell> {
        let rows = self.vt.screen.grid.rows();
        let cols = self.vt.screen.grid.cols();
        let mut row = from.row.max(0) as usize;
        let mut col = from.col.max(0) as usize;
        while row < rows && (row as i64, col as i64) < (end.row, end.col) {
            if col >= cols {
                row += 1;
                col = 0;
                continue;
            }
            if is_inline_suggestion_cell(self.vt.screen.grid.get(row, col)) {
                return Some(click_cursor::Cell::new(row as i64, col as i64));
            }
            col += 1;
        }
        None
    }

    /// Arrow-key bytes that walk the shell's line editor to a clicked cell, or
    /// nothing when this click must not move it.
    ///
    /// `click_row`/`click_col` are viewport coordinates, which only line up
    /// with the grid while the scrollback is at the bottom — the
    /// `scrolled_back` guard is what makes that assumption safe.
    pub fn click_cursor_move(&self, click_row: usize, click_col: usize, enabled: bool) -> Vec<u8> {
        let guards = click_cursor::Guards {
            enabled,
            mouse_reporting: self.is_mouse_enabled(),
            alt_screen: self.vt.screen.use_alt_buffer,
            scrolled_back: self.scroll_offset != 0,
            phase: self.shell_phase(),
        };
        if !click_cursor::click_may_move_cursor(&guards) {
            return Vec::new();
        }

        let columns = self.vt.screen.grid.cols() as i64;
        let cursor = click_cursor::Cell::new(
            self.vt.screen.cursor_row as i64,
            self.vt.screen.cursor_col as i64,
        );
        let click = click_cursor::Cell::new(click_row as i64, click_col as i64);
        let Some(span) = self.editable_span() else {
            return Vec::new();
        };
        // The pinned core still clamps every out-of-span click to Home/End.
        // Refuse rows belonging to completed blocks here so selecting history
        // cannot silently move the live shell cursor.
        let first_row = span.start.row.min(span.end.row);
        let last_row = span.start.row.max(span.end.row);
        if click.row < first_row || click.row > last_row {
            return Vec::new();
        }
        let Some(target) = click_cursor::target_cell(cursor, click, columns, Some(span)) else {
            return Vec::new();
        };

        let steps = click_cursor::char_steps(cursor, target, columns, |row, col| {
            row >= 0
                && col >= 0
                && (row as usize) < self.vt.screen.grid.rows()
                && (col as usize) < self.vt.screen.grid.cols()
                && self
                    .vt
                    .screen
                    .grid
                    .get(row as usize, col as usize)
                    .flags
                    .wide_continuation()
        });
        click_cursor::arrow_bytes(steps, self.is_application_cursor_keys())
    }

    pub fn is_application_keypad(&self) -> bool {
        self.vt.protocol.modes().contains(&66)
    }

    pub fn backarrow_mode(&self) -> bool {
        self.vt.protocol.modes().contains(&67)
    }

    pub fn keyboard_enhancement_flags(&self) -> u16 {
        self.vt.protocol.keyboard_enhancement_flags()
    }

    pub fn keyboard_report_state(&self) -> (u16, u64) {
        (
            self.keyboard_enhancement_flags(),
            self.vt.protocol.keyboard_report_generation(),
        )
    }

    pub fn xterm_modify_other_keys(&self) -> u16 {
        self.vt.protocol.xterm_modify_other_keys()
    }

    pub fn xterm_format_other_keys(&self) -> u16 {
        self.vt.protocol.xterm_format_other_keys()
    }

    /// True only when the app asked for every key press as an escape code, i.e.
    /// the Kitty "report all keys" flag (0b1000). Private mode 2031 is *not* a
    /// keyboard mode — it is the in-band light/dark theme-change notification
    /// (VTE/foot/contour), which apps such as the Claude CLI enable on startup.
    /// Treating it as a keyboard mode turned ordinary typing into CSI-u reports
    /// and lost the shifted form of every character.
    pub fn is_report_all_keys_enabled(&self) -> bool {
        (self.vt.protocol.keyboard_enhancement_flags() & 0b1000) != 0
    }

    pub fn build_paste_event(&mut self, mime_types: &[String]) -> Vec<u8> {
        self.osc5522
            .issue_paste(mime_types, uuid::Uuid::new_v4().to_string(), |value| {
                base64::engine::general_purpose::STANDARD.encode(value.as_bytes())
            })
    }

    pub fn take_clipboard_read_requests(&mut self) -> Vec<ClipboardReadRequest> {
        self.osc5522.take_requests()
    }

    /// Plan the complete identity document before any viewport slicing. The
    /// scrollback half uses compressed-row layout metadata only, so even a
    /// very deep history stays cold until visible cells are requested.
    #[allow(dead_code)] // P1 plan core; consumer wiring lands in the collapse slice.
    fn identity_projection_plan(&self, cols: usize) -> ProjectionPlan {
        let history_layouts = self
            .scrollback
            .iter()
            .enumerate()
            .map(|(absolute_row, line)| history_row_layout(line, absolute_row));
        let history_len = self.scrollback.len();
        let grid_layouts = self
            .vt
            .screen
            .grid
            .iter()
            .enumerate()
            .map(|(grid_row, cells)| {
                RawRowLayout::from_cells(
                    cells,
                    self.vt.screen.grid.row_wrapped[grid_row],
                    history_len + grid_row,
                    self.vt.screen.grid.row_ids()[grid_row],
                )
            });
        ProjectionPlan::identity(history_layouts, grid_layouts, cols.max(1))
    }

    /// Resolve requested collapse ids against the exact finalized-zone
    /// provenance captured by the terminal. Any stale/malformed candidate is
    /// ignored, and every member of an overlapping component is rejected so
    /// policy order can never decide which block wins.
    #[allow(dead_code)] // P1 plan core; consumer wiring lands in the next slice.
    fn resolved_collapses(&self, policy: &ProjectionPolicy) -> Vec<ResolvedCollapse> {
        let mut candidates: Vec<_> = policy
            .collapsed_zone_ids()
            .filter_map(|zone_id| self.resolve_finished_output(zone_id))
            .collect();
        candidates.sort_unstable_by_key(|collapse| {
            (
                collapse.start_absolute,
                collapse.range.start.col,
                collapse.end_absolute,
                collapse.range.end.col,
                collapse.range.zone_id,
            )
        });

        let mut rejected = vec![false; candidates.len()];
        let mut group_start = 0usize;
        while group_start < candidates.len() {
            let mut group_end = group_start + 1;
            let mut furthest_end = (
                candidates[group_start].end_absolute,
                candidates[group_start].range.end.col,
            );
            while group_end < candidates.len() {
                let next_start = (
                    candidates[group_end].start_absolute,
                    candidates[group_end].range.start.col,
                );
                if next_start >= furthest_end {
                    break;
                }
                furthest_end = furthest_end.max((
                    candidates[group_end].end_absolute,
                    candidates[group_end].range.end.col,
                ));
                group_end += 1;
            }
            if group_end - group_start > 1 {
                rejected[group_start..group_end].fill(true);
            }
            group_start = group_end;
        }

        candidates
            .into_iter()
            .zip(rejected)
            .filter_map(|(collapse, rejected)| (!rejected).then_some(collapse))
            .collect()
    }

    /// Only retained semantic starts with column-zero evidence may acquire a
    /// separator. The first block and ambiguous/shared-row starts stay intact.
    /// At most MAX_COMMAND_ZONES separators can be introduced into a document.
    fn block_spacing_boundaries(&self, enabled: bool) -> SmallVec<[RawRowId; 4]> {
        if !enabled {
            return SmallVec::new();
        }
        // Keep the semantic index before filtering eviction: an evicted
        // prompt can leave a retained output prefix before the next block.
        let mut starts: Vec<(usize, bool, bool)> = self
            .command_zones
            .iter()
            .enumerate()
            .filter(|(_, zone)| !zone.rows_evicted)
            .map(|(index, zone)| {
                (
                    zone.prompt_start,
                    index > 0,
                    zone.command.is_none()
                        && zone.output_start_col == 0
                        && zone.output_start == Some(zone.prompt_start),
                )
            })
            .collect();
        if let Some(start) = self.running_zone_start().or_else(|| self.live_prompt_row()) {
            starts.push((start, !self.command_zones.is_empty(), false));
        }
        starts.sort_unstable_by_key(|(start, _, _)| *start);
        starts
            .iter()
            .enumerate()
            .filter_map(|(index, &(start, eligible, background))| {
                if !eligible
                    || index > 0 && starts[index - 1].0 == start
                    || starts.get(index + 1).is_some_and(|next| next.0 == start)
                {
                    return None;
                }
                let row = self.raw_row_id_at_absolute(start)?;
                let previous = start.checked_sub(1)?;
                let wrapped = if previous < self.scrollback.len() {
                    self.scrollback[previous].is_wrapped
                } else {
                    *self
                        .vt
                        .screen
                        .grid
                        .row_wrapped
                        .get(previous - self.scrollback.len())?
                };
                (!wrapped && (background || self.spacing_prompt_rows.contains(&row))).then_some(row)
            })
            .collect()
    }

    /// Unused live-grid tail only: preserve the cursor, every styled/occupied
    /// cell, and the six-row input card. Raw terminal storage remains untouched.
    fn native_chrome_tail_rows(&self, policy: &ProjectionPolicy) -> usize {
        // Kitty placements are independent of cell contents. Until their exact
        // footprint is proven clear, retain the entire live grid conservatively.
        if policy.chat || !policy.native_chrome || self.has_active_kitty_placements() {
            return 0;
        }
        let Some(start) = self.running_zone_start().or_else(|| self.live_prompt_row()) else {
            return 0;
        };
        let protected = (self.scrollback.len() + self.vt.screen.cursor_row + 1)
            .max(
                self.active_app_extent_row()
                    .map_or(0, |row| row.saturating_add(1)),
            )
            .max(start.saturating_add(crate::block_mode::MIN_INPUT_ROWS));
        (0..self.vt.screen.grid.rows())
            .rev()
            .take_while(|&row| {
                self.scrollback.len() + row >= protected
                    && !self.vt.screen.grid.row_wrapped[row]
                    && row
                        .checked_sub(1)
                        .is_none_or(|previous| !self.vt.screen.grid.row_wrapped[previous])
                    && self.vt.screen.grid[row]
                        .iter()
                        .all(|cell| *cell == TerminalCell::default())
            })
            .count()
    }

    fn native_chrome_boundaries(&self, policy: &ProjectionPolicy) -> SmallVec<[ChromeBoundary; 4]> {
        if policy.chat || !policy.native_chrome {
            return SmallVec::new();
        }
        let standalone = |start: usize, background: bool| {
            let row = self.raw_row_id_at_absolute(start)?;
            let wrapped = start.checked_sub(1).is_some_and(|previous| {
                if previous < self.scrollback.len() {
                    self.scrollback[previous].is_wrapped
                } else {
                    self.vt
                        .screen
                        .grid
                        .row_wrapped
                        .get(previous - self.scrollback.len())
                        .copied()
                        .unwrap_or(true)
                }
            });
            (!wrapped && (background || self.spacing_prompt_rows.contains(&row))).then_some(row)
        };
        let mut boundaries: SmallVec<[ChromeBoundary; 4]> = self
            .command_zones
            .iter()
            .filter(|zone| !zone.rows_evicted)
            .filter_map(|zone| {
                standalone(
                    zone.prompt_start,
                    zone.command.is_none()
                        && zone.output_start_col == 0
                        && zone.output_start == Some(zone.prompt_start),
                )
                .map(|next| ChromeBoundary {
                    next,
                    kind: ChromeKind::Header { zone_id: zone.id },
                    rows: 1,
                })
            })
            .collect();
        if policy.organism_rows == 0 {
            // Reserve the same header while the prompt is being edited and
            // while its command runs. Completion fills this existing row;
            // inserting it only at D would move already-painted output down.
            // The next zone id is not an actionable finished capability until
            // that exact zone has actually been retained by the terminal.
            if let Some(next) = self
                .running_zone_start()
                .or_else(|| self.live_prompt_row())
                .and_then(|start| standalone(start, false))
            {
                boundaries.push(ChromeBoundary {
                    next,
                    kind: ChromeKind::Header {
                        zone_id: self.next_zone_id,
                    },
                    rows: 1,
                });
            }
        } else if let Some(next) = self
            .running_zone_start()
            .or_else(|| self.live_prompt_row())
            .and_then(|start| standalone(start, false))
        {
            boundaries.push(ChromeBoundary {
                next,
                kind: ChromeKind::Organism,
                rows: policy.organism_rows,
            });
        }
        // Shared-row lifecycle boundaries are ambiguous; no chrome may claim them.
        let mut counts = BTreeMap::new();
        for b in &boundaries {
            *counts.entry(b.next).or_insert(0) += 1;
        }
        boundaries.retain(|b| counts[&b.next] == 1);
        boundaries
    }

    #[allow(dead_code)] // P1 plan core; consumer wiring lands in the next slice.
    #[cfg(test)]
    fn collapsed_projection_plan(&self, cols: usize, policy: &ProjectionPolicy) -> ProjectionPlan {
        let mut identity = self.identity_projection_plan(cols);
        if let Some(key) = self.chat_plan_key(policy) {
            return self.chat_projection_plan(identity, &key, policy.revision());
        }
        if policy.is_identity() {
            identity.policy_revision = policy.revision();
            return identity;
        }
        let collapses = self.resolved_collapses(policy);
        identity
            .splice_collapses(&collapses, policy.revision())
            .splice_block_spacing(&self.block_spacing_boundaries(policy.block_spacing))
            .splice_native_chrome(
                &self.native_chrome_boundaries(policy),
                self.native_chrome_tail_rows(policy),
                self.vt.screen.grid.rows(),
            )
    }

    fn checked_collapsed_projection_plan(
        &mut self,
        cols: usize,
        policy: &ProjectionPolicy,
    ) -> Result<Option<std::sync::Arc<ProjectionPlan>>, ProjectionUnavailable> {
        let key = self.projection_plan_cache_key(cols, policy);
        let cached_failure =
            self.projection_failure_cache
                .as_ref()
                .and_then(|(old, grid, offset, reason)| {
                    (*old == key && *grid == self.grid_version && *offset == self.scroll_offset)
                        .then_some(*reason)
                });
        let result =
            cached_failure.map_or_else(|| self.cached_projection_preflight(true, policy), Err);
        if let Err(reason) = result {
            self.projection_failure_cache =
                Some((key, self.grid_version, self.scroll_offset, reason));
            self.projection_scroll_guard.revoke();
            self.projection_failure = Some(reason);
            self.projection_plan_cache = None;
            self.projected_viewport_cache = None;
            self.clear_text_selection();
            return Err(reason);
        }
        self.projection_failure_cache = None;
        Ok(self.unchecked_collapsed_projection_plan(cols, policy))
    }

    #[cfg(test)]
    fn cached_collapsed_projection_plan(
        &mut self,
        cols: usize,
        policy: &ProjectionPolicy,
    ) -> Option<std::sync::Arc<ProjectionPlan>> {
        self.checked_collapsed_projection_plan(cols, policy)
            .expect("test projection within budget")
    }

    fn unchecked_collapsed_projection_plan(
        &mut self,
        cols: usize,
        policy: &ProjectionPolicy,
    ) -> Option<std::sync::Arc<ProjectionPlan>> {
        let key = self.projection_plan_cache_key(cols, policy);
        if policy.chat && key.chat.is_none() {
            return None;
        }
        if let Some((cached_key, plan)) = &self.projection_plan_cache {
            if *cached_key == key {
                return (policy.retain_identity_canvas || plan.has_transforms())
                    .then(|| std::sync::Arc::clone(plan));
            }
        }
        if let Some(plan) = self.advance_spaced_projection_plan(&key) {
            return (policy.retain_identity_canvas || plan.has_transforms()).then_some(plan);
        }
        let collapses = self.resolved_collapses(policy);
        if !policy.retain_identity_canvas
            && collapses.is_empty()
            && key.spacing_boundaries.is_empty()
            && key.chrome_boundaries.is_empty()
            && key.chat.is_none()
        {
            return None;
        }
        #[cfg(test)]
        PROJECTION_PLAN_BUILD_COUNT.with(|count| count.set(count.get().saturating_add(1)));
        let mut plan = if let Some(chat) = &key.chat {
            self.chat_projection_plan(self.identity_projection_plan(cols), chat, policy.revision())
        } else {
            self.identity_projection_plan(cols)
                .splice_collapses(&collapses, policy.revision())
                .splice_block_spacing(&key.spacing_boundaries)
                .splice_native_chrome(&key.chrome_boundaries, key.chrome_tail_rows, key.rows)
        };
        if let Some(floor) = policy.inline_scope_floor {
            plan.retain_source_suffix(floor);
        }
        // Cache an ineffective plan too: a proven prompt can still share a
        // reflowed row, and idle redraws must not repeatedly rebuild history.
        plan.plan_revision = self.next_projection_plan_revision;
        if self.next_projection_plan_revision != 0 {
            self.next_projection_plan_revision = self
                .next_projection_plan_revision
                .checked_add(1)
                .unwrap_or(0);
        }
        let plan = std::sync::Arc::new(plan);
        self.projection_plan_cache = Some((key, std::sync::Arc::clone(&plan)));
        (policy.retain_identity_canvas || plan.has_transforms()).then_some(plan)
    }

    /// Reuse unchanged history during ordinary streaming in the default
    /// spaced or native-header view. Only certified full-screen scrolls qualify; wraps across
    /// the history/grid seam, collapse, resize, ownership changes and edits
    /// retain the cold builder. Prefix eviction rebases metadata in-place,
    /// avoiding per-history-row layout allocations even at the scrollback cap.
    fn advance_spaced_projection_plan(
        &mut self,
        key: &ProjectionPlanCacheKey,
    ) -> Option<std::sync::Arc<ProjectionPlan>> {
        let (old, plan) = self.projection_plan_cache.as_ref()?;
        let scrolled = usize::try_from(
            key.full_screen_scroll_revision
                .checked_sub(old.full_screen_scroll_revision)?,
        )
        .ok()?;
        let evicted = old
            .history_len
            .checked_add(scrolled)?
            .checked_sub(key.history_len)?;
        if old.inline_scope_floor.is_some()
            || key.inline_scope_floor.is_some()
            || old.chat.is_some()
            || key.chat.is_some()
            || scrolled == 0
            || scrolled > old.rows
            || evicted > old.history_len
            || old.block_spacing != key.block_spacing
            || (!key.block_spacing && key.chrome_boundaries.is_empty())
            || !old.policy_ids.is_empty()
            || !key.policy_ids.is_empty()
            || old.policy_revision != key.policy_revision
            || old.spacing_boundaries != key.spacing_boundaries
            || old.chrome_boundaries != key.chrome_boundaries
            || old.chrome_tail_rows > 0
            || key.chrome_tail_rows > 0
            || old.cols != key.cols
            || old.rows != key.rows
            || old.next_zone_id != key.next_zone_id
            || old.zone_count != key.zone_count
            || old.provenance_count != key.provenance_count
            || key.scrollback_pushes.checked_sub(old.scrollback_pushes)? != scrolled as u64
            || key
                .row_identity_revision
                .checked_sub(old.row_identity_revision)?
                != scrolled as u64
            || key.history_revision.checked_sub(old.history_revision)?
                != (scrolled + evicted) as u64
            || std::sync::Arc::strong_count(plan) != 1
        {
            return None;
        }
        let retained_history = old.history_len - evicted;
        if retained_history > 0 && self.scrollback.get(retained_history - 1)?.is_wrapped {
            return None;
        }
        // These identities certify a pure append/front-eviction operation,
        // excluding partial scrolling regions, row insertion and screen swaps.
        if self.scrollback.front()?.raw_row_id() != plan.raw_rows.get(evicted)?.raw_row
            || old.grid_row_ids[scrolled..] != key.grid_row_ids[..key.rows - scrolled]
            || (0..scrolled).any(|index| {
                self.scrollback
                    .get(retained_history + index)
                    .map(ScrollbackLine::raw_row_id)
                    != old.grid_row_ids.get(index).copied()
            })
        {
            return None;
        }
        let mut tail_start = plan.raw_rows.get(old.history_len)?.first_view_row?;
        while tail_start > 0
            && matches!(
                plan.rows[tail_start - 1].kind,
                ProjectedRowKind::BlockSpacer { .. } | ProjectedRowKind::BlockChrome { .. }
            )
        {
            tail_start -= 1;
        }
        let remove_rows = if evicted == 0 {
            0
        } else {
            let mut first = plan.raw_rows.get(evicted)?.first_view_row?;
            let row = plan.rows.get(first)?;
            // A reflow row sharing the evicted prefix must be replanned from
            // source; never retain a partial logical line under new columns.
            if row
                .raw_slices
                .first()
                .is_some_and(|slice| slice.view_col_start != 0 || slice.source.col_start != 0)
                || row
                    .raw_slices
                    .iter()
                    .any(|slice| slice.source.absolute_row < evicted)
            {
                return None;
            }
            // A native header/status immediately before the first retained
            // raw row belongs to that row, not to the evicted prefix. Keep it
            // just as the cold builder does. A leading BlockSpacer, however,
            // is intentionally omitted by the cold builder and stays evicted.
            while first > 0
                && matches!(
                    plan.rows[first - 1].kind,
                    ProjectedRowKind::BlockChrome { boundary, .. }
                        if boundary.next == plan.raw_rows[evicted].raw_row
                )
            {
                first -= 1;
            }
            first
        };
        if remove_rows > tail_start {
            return None;
        }
        let view_base = tail_start - remove_rows;
        let history_layouts = self
            .scrollback
            .iter()
            .skip(retained_history)
            .enumerate()
            .map(|(index, line)| history_row_layout(line, index));
        let grid_layouts = self
            .vt
            .screen
            .grid
            .iter()
            .enumerate()
            .map(|(index, cells)| {
                RawRowLayout::from_cells(
                    cells,
                    self.vt.screen.grid.row_wrapped[index],
                    scrolled + index,
                    self.vt.screen.grid.row_ids()[index],
                )
            });
        let mut suffix = ProjectionPlan::identity(history_layouts, grid_layouts, key.cols)
            .splice_block_spacing_after(&key.spacing_boundaries, view_base > 0)
            .splice_native_chrome(&key.chrome_boundaries, key.chrome_tail_rows, key.rows);
        for row in &mut suffix.rows {
            for slice in &mut row.raw_slices {
                slice.source.absolute_row += retained_history;
            }
            if let Some(source) = row.row_source.as_mut() {
                source.raw_absolute_row += retained_history;
            }
        }
        for row in &mut suffix.raw_rows {
            row.absolute_row += retained_history;
            row.first_view_row = row.first_view_row.map(|value| value + view_base);
            row.last_view_row = row.last_view_row.map(|value| value + view_base);
        }
        let old_history_len = old.history_len;
        let old_grid_rows = old.rows;
        let removed_tail_spacers = plan.rows.len() - tail_start - old_grid_rows;
        let removed_prefix_spacers = plan.rows[..remove_rows]
            .iter()
            .filter(|row| {
                matches!(
                    row.kind,
                    ProjectedRowKind::BlockSpacer { .. } | ProjectedRowKind::BlockChrome { .. }
                )
            })
            .count();
        let (cached_key, cached_plan) = self.projection_plan_cache.as_mut()?;
        let plan = std::sync::Arc::get_mut(cached_plan)?;
        plan.rows.truncate(tail_start);
        plan.rows.drain(..remove_rows);
        plan.raw_rows.truncate(old_history_len);
        plan.raw_rows.drain(..evicted);
        let mut retained_slices = 0;
        if evicted > 0 {
            for row in &mut plan.rows {
                for slice in &mut row.raw_slices {
                    slice.source.absolute_row -= evicted;
                }
                if let Some(source) = row.row_source.as_mut() {
                    source.raw_absolute_row -= evicted;
                }
                retained_slices += row.raw_slices.len();
            }
            for row in &mut plan.raw_rows {
                row.absolute_row -= evicted;
                row.first_view_row = row.first_view_row.map(|value| value - remove_rows);
                row.last_view_row = row.last_view_row.map(|value| value - remove_rows);
            }
        } else {
            // The retained prefix is immutable; derive its count without
            // walking it (all removed tail rows belong to the old live grid).
            retained_slices = plan.raw_slice_count.saturating_sub(old_grid_rows);
        }
        plan.raw_slice_count = retained_slices + suffix.raw_slice_count;
        plan.spacer_count =
            plan.spacer_count - removed_tail_spacers - removed_prefix_spacers + suffix.spacer_count;
        plan.rows.extend(suffix.rows);
        plan.raw_rows.extend(suffix.raw_rows);
        plan.plan_revision = self.next_projection_plan_revision;
        if self.next_projection_plan_revision != 0 {
            self.next_projection_plan_revision = self
                .next_projection_plan_revision
                .checked_add(1)
                .unwrap_or(0);
        }
        *cached_key = key.clone();
        Some(std::sync::Arc::clone(cached_plan))
    }

    fn projection_plan_cache_key(
        &self,
        cols: usize,
        policy: &ProjectionPolicy,
    ) -> ProjectionPlanCacheKey {
        ProjectionPlanCacheKey {
            history_revision: self.history_revision,
            history_len: self.scrollback.len(),
            scrollback_pushes: self.scrollback_pushes,
            full_screen_scroll_revision: self.full_screen_scroll_revision,
            grid_row_ids: self.vt.screen.grid.row_ids().iter().copied().collect(),
            row_identity_revision: self.vt.screen.grid.identity_revision(),
            rows: self.vt.screen.grid.rows(),
            cols,
            row_wrapped: self.vt.screen.grid.row_wrapped.iter().copied().collect(),
            policy_revision: policy.revision(),
            policy_ids: policy.ids(),
            block_spacing: policy.block_spacing,
            retain_identity_canvas: policy.retain_identity_canvas,
            inline_scope_floor: policy.inline_scope_floor,
            spacing_boundaries: self.block_spacing_boundaries(policy.block_spacing),
            chrome_boundaries: self.native_chrome_boundaries(policy),
            chrome_tail_rows: self.native_chrome_tail_rows(policy),
            next_zone_id: self.next_zone_id,
            zone_count: self.command_zones.len(),
            provenance_count: self.finished_output_provenance.len(),
            chat: self.chat_plan_key(policy),
        }
    }

    /// Test oracle for the future viewport-slice materializer. It intentionally
    /// consumes only `RawSlice::source`; missing raw origins must never erase
    /// terminal bytes from the projected document.
    #[cfg(test)]
    fn materialize_identity_projection_plan(
        &self,
        plan: &ProjectionPlan,
    ) -> Vec<Vec<TerminalCell>> {
        let mut history_cache: HashMap<usize, Vec<TerminalCell>> = HashMap::new();
        plan.rows
            .iter()
            .map(|planned_row| {
                let mut cells = vec![TerminalCell::default(); plan.cols];
                for slice in &planned_row.raw_slices {
                    let source = if slice.source.absolute_row < self.scrollback.len() {
                        history_cache
                            .entry(slice.source.absolute_row)
                            .or_insert_with(|| {
                                decompress_history_row(&self.scrollback[slice.source.absolute_row])
                            })
                            .as_slice()
                    } else {
                        let grid_row = slice.source.absolute_row - self.scrollback.len();
                        &self.vt.screen.grid[grid_row]
                    };
                    let source_end = slice.source.col_start + slice.len;
                    let view_end = slice.view_col_start + slice.len;
                    cells[slice.view_col_start..view_end]
                        .copy_from_slice(&source[slice.source.col_start..source_end]);
                    if slice.narrow_wide_body {
                        cells[slice.view_col_start].flags.set_wide(false);
                    }
                }
                cells
            })
            .collect()
    }

    fn reflow_projected_origins(
        lines: &[ScrollbackLine],
        new_cols: usize,
        raw_absolute_start: usize,
    ) -> Vec<ProjectedLine> {
        let mut result = Vec::new();
        let mut i = 0;

        while i < lines.len() {
            let group_first_source = lines[i].raw_row_id().is_tracked().then_some(RowSource {
                raw_row: lines[i].raw_row_id(),
                raw_absolute_row: raw_absolute_start + i,
            });
            let mut logical_cells: Vec<TerminalCell> = Vec::new();
            let mut logical_spans: Vec<LineOriginSpan> = Vec::new();
            let mut unknown_margin = false;
            let mut append_line = |line: &ScrollbackLine, raw_absolute_row: usize| {
                let decompressed = decompress_history_row(line);
                unknown_margin |= line.has_uncertain_reference_boundary();
                let retained =
                    &decompressed[..line.reference_content_len().min(decompressed.len())];
                let view_col_start = logical_cells.len();
                logical_cells.extend_from_slice(retained);
                if !retained.is_empty() && line.raw_row_id().is_tracked() {
                    logical_spans.push(LineOriginSpan {
                        view_col_start,
                        view_col_end: logical_cells.len(),
                        raw_row: line.raw_row_id(),
                        raw_col_start: 0,
                        raw_absolute_row,
                    });
                }
            };

            append_line(&lines[i], raw_absolute_start + i);
            while i < lines.len() && lines[i].is_wrapped {
                i += 1;
                if i < lines.len() {
                    append_line(&lines[i], raw_absolute_start + i);
                }
            }
            // A logical line that ends beyond retained history has no trusted
            // successor here. Never join it to copied live grid rows.
            let file_links_blocked = unknown_margin || i == lines.len();
            i += 1;

            if logical_cells.is_empty() {
                result.push(ProjectedLine {
                    cells: vec![TerminalCell::default(); new_cols],
                    spans: Vec::new(),
                    row_source: group_first_source,
                    continues: false,
                    wrapped: false,
                    wrap_margin: WrapMargin::Unknown,
                    file_links_blocked,
                });
                continue;
            }

            if new_cols == 1 {
                for (logical_col, cell) in logical_cells.iter().enumerate() {
                    if cell.flags.wide_continuation() {
                        continue;
                    }
                    let mut projected_cell = *cell;
                    projected_cell.flags.set_wide(false);
                    let spans = logical_spans
                        .iter()
                        .find(|span| {
                            (span.view_col_start..span.view_col_end).contains(&logical_col)
                        })
                        .map(|span| {
                            vec![LineOriginSpan {
                                view_col_start: 0,
                                view_col_end: 1,
                                raw_row: span.raw_row,
                                raw_col_start: span.raw_col_start + logical_col
                                    - span.view_col_start,
                                raw_absolute_row: span.raw_absolute_row,
                            }]
                        })
                        .unwrap_or_default();
                    result.push(ProjectedLine {
                        cells: vec![projected_cell],
                        row_source: spans.first().map(|span| RowSource {
                            raw_row: span.raw_row,
                            raw_absolute_row: span.raw_absolute_row,
                        }),
                        spans,
                        continues: logical_col > 0,
                        wrapped: logical_col + 1 + usize::from(cell.flags.wide())
                            < logical_cells.len(),
                        wrap_margin: WrapMargin::Unknown,
                        file_links_blocked,
                    });
                }
                continue;
            }

            let mut offset = 0;
            while offset < logical_cells.len() {
                let mut end = (offset + new_cols).min(logical_cells.len());
                let early_wide = end < logical_cells.len()
                    && logical_cells[end].flags.wide_continuation()
                    && end > offset;
                if early_wide {
                    end -= 1;
                }
                let wrapped = end < logical_cells.len();
                let wrap_margin = if file_links_blocked || !wrapped {
                    WrapMargin::Unknown
                } else if early_wide {
                    WrapMargin::SyntheticGap
                } else if logical_cells[end - 1].is_written_space() {
                    WrapMargin::WrittenSpace
                } else {
                    WrapMargin::Unknown
                };
                let spans: Vec<LineOriginSpan> = logical_spans
                    .iter()
                    .filter_map(|span| {
                        let overlap_start = span.view_col_start.max(offset);
                        let overlap_end = span.view_col_end.min(end);
                        (overlap_start < overlap_end).then(|| LineOriginSpan {
                            view_col_start: overlap_start - offset,
                            view_col_end: overlap_end - offset,
                            raw_row: span.raw_row,
                            raw_col_start: span.raw_col_start + overlap_start - span.view_col_start,
                            raw_absolute_row: span.raw_absolute_row,
                        })
                    })
                    .collect();
                let mut cells = logical_cells[offset..end].to_vec();
                cells.resize(new_cols, TerminalCell::default());
                let row_source = spans.first().map(|span| RowSource {
                    raw_row: span.raw_row,
                    raw_absolute_row: span.raw_absolute_row,
                });
                result.push(ProjectedLine {
                    cells,
                    spans,
                    row_source,
                    continues: offset > 0,
                    wrapped,
                    wrap_margin,
                    file_links_blocked,
                });
                offset = end;
            }
        }

        result
    }

    fn live_view_provenance(&self, rows: usize, cols: usize) -> ProjectedProvenance {
        let mut origin_spans = Vec::with_capacity(rows);
        let mut row_sources = Vec::with_capacity(rows);
        for (view_row, raw_row) in self
            .vt
            .screen
            .grid
            .row_ids()
            .iter()
            .copied()
            .take(rows)
            .enumerate()
        {
            let source = raw_row.is_tracked().then_some(RowSource {
                raw_row,
                raw_absolute_row: self.scrollback.len() + view_row,
            });
            row_sources.push(source);
            if let Some(source) = source {
                origin_spans.push(OriginSpan {
                    view_row,
                    view_col_start: 0,
                    view_col_end: cols,
                    raw_row: source.raw_row,
                    raw_col_start: 0,
                    raw_absolute_row: source.raw_absolute_row,
                });
            }
        }
        ProjectedProvenance {
            origin_spans,
            row_sources,
        }
    }

    fn materialize_scrolled_viewport(
        &self,
        rows: usize,
        cols: usize,
    ) -> (VisibleRows, ProjectedProvenance) {
        let mut start_idx = self
            .scrollback
            .len()
            .saturating_sub(self.scroll_offset + rows);
        while start_idx > 0 && self.scrollback[start_idx - 1].is_wrapped {
            start_idx -= 1;
        }
        let history: Vec<_> = self.scrollback.iter().skip(start_idx).cloned().collect();
        let reflowed = Self::reflow_projected_origins(&history, cols, start_idx);
        let skip = reflowed.len().saturating_sub(self.scroll_offset + rows);
        let visible_start = skip + (reflowed.len() - skip).saturating_sub(self.scroll_offset);
        let history_rows = (reflowed.len() - visible_start).min(rows);
        let history = &reflowed[visible_start..visible_start + history_rows];
        let mut cells: Vec<Vec<TerminalCell>> =
            history.iter().map(|line| line.cells.clone()).collect();
        let mut row_sources: Vec<_> = history.iter().map(|line| line.row_source).collect();
        let mut wraps = Vec::with_capacity(rows);
        let mut margins = Vec::with_capacity(rows);
        let mut blocked = Vec::with_capacity(rows);
        let mut spans = Vec::new();
        let mut clipped_start = history.first().is_some_and(|line| line.continues);
        for (view_row, line) in history.iter().enumerate() {
            let wrap_visible = line.wrapped && view_row + 1 < history_rows;
            wraps.push(wrap_visible);
            margins.push(if wrap_visible {
                line.wrap_margin
            } else {
                WrapMargin::Unknown
            });
            blocked.push(clipped_start || line.file_links_blocked);
            clipped_start &= line.wrapped;
            spans.extend(line.spans.iter().map(|span| OriginSpan {
                view_row,
                view_col_start: span.view_col_start,
                view_col_end: span.view_col_end,
                raw_row: span.raw_row,
                raw_col_start: span.raw_col_start,
                raw_absolute_row: span.raw_absolute_row,
            }));
        }
        if history.last().is_some_and(|line| line.wrapped) {
            // The clipped tail cannot nominate a shorter file fragment either.
            let first = history
                .iter()
                .rposition(|line| !line.wrapped)
                .map_or(0, |row| row + 1);
            blocked[first..].fill(true);
        }

        let mut clipped_live_start = self.scrollback.back().is_some_and(|line| line.is_wrapped);
        for (grid_row, raw_row) in self.vt.screen.grid.row_ids().iter().copied().enumerate() {
            let view_row = history_rows + grid_row;
            if view_row >= rows {
                break;
            }
            cells.push(self.normalize_line_width(self.vt.screen.grid[grid_row].to_vec(), cols));
            let wrapped = self.vt.screen.grid.row_wrapped[grid_row];
            let wrap_visible = wrapped && view_row + 1 < rows;
            wraps.push(wrap_visible);
            margins.push(if wrap_visible {
                self.vt.screen.grid.wrap_margin(grid_row)
            } else {
                WrapMargin::Unknown
            });
            blocked.push(clipped_live_start);
            clipped_live_start &= wrapped;
            if wrapped && !wrap_visible {
                let first = wraps[history_rows..view_row]
                    .iter()
                    .rposition(|wrapped| !wrapped)
                    .map_or(history_rows, |row| history_rows + row + 1);
                blocked[first..].fill(true);
            }
            let row_source = raw_row.is_tracked().then_some(RowSource {
                raw_row,
                raw_absolute_row: self.scrollback.len() + grid_row,
            });
            row_sources.push(row_source);
            if let Some(row_source) = row_source {
                spans.push(OriginSpan {
                    view_row,
                    view_col_start: 0,
                    view_col_end: cols,
                    raw_row: row_source.raw_row,
                    raw_col_start: 0,
                    raw_absolute_row: row_source.raw_absolute_row,
                });
            }
        }

        while cells.len() < rows {
            cells.push(self.blank_line(cols));
            row_sources.push(None);
            wraps.push(false);
            margins.push(WrapMargin::Unknown);
            blocked.push(false);
        }

        (
            VisibleRows::materialized_with_wrap_margins(cells, margins)
                .with_history_links(wraps, blocked),
            ProjectedProvenance {
                origin_spans: spans,
                row_sources,
            },
        )
    }

    /// Return the identity history projection over the exact cached raw frame
    /// or materialized history rows, with stable, fail-closed raw provenance
    /// and revision metadata.
    pub fn get_projected_viewport(
        &mut self,
        block_mode: bool,
    ) -> std::sync::Arc<ProjectedViewport> {
        if let Some(reason) = self.projection_failure {
            return self.unavailable_viewport(reason);
        }
        if let Err(reason) = self.cached_raw_preflight(
            self.vt.screen.grid.rows(),
            self.vt.screen.grid.cols().max(1),
        ) {
            return self.unavailable_viewport(reason);
        }

        // Identity and bypass coordinates are raw-buffer coordinates. A
        // projected selection can never cross this boundary, while an
        // existing raw selection remains valid and must be preserved.
        self.projected_selection = None;
        if self.vt.screen.use_alt_buffer {
            self.scroll_offset = 0;
        }
        let rows = self.vt.screen.grid.rows();
        let cols = if rows > 0 {
            self.vt.screen.grid.row_len()
        } else {
            80
        };
        let mode = if block_mode && !self.vt.screen.use_alt_buffer {
            ProjectionMode::Identity
        } else {
            ProjectionMode::Bypass
        };
        let key = ProjectedViewportCacheKey {
            canvas_head: false,
            cursor: self.frame_cursor(),
            grid_version: self.grid_version,
            history_revision: self.history_revision,
            row_identity_revision: self.vt.screen.grid.identity_revision(),
            scroll_offset: self.scroll_offset,
            rows,
            cols,
            use_alt_buffer: self.vt.screen.use_alt_buffer,
            mode,
            policy_revision: 0,
            policy_ids: SmallVec::new(),
            block_spacing: false,
            retain_identity_canvas: false,
            inline_scope_floor: None,
            spacing_boundaries: SmallVec::new(),
            chrome_boundaries: SmallVec::new(),
            chrome_tail_rows: 0,
            view_scroll_offset: self.scroll_offset,
            chat: None,
        };
        if let Some((cached_key, viewport)) = &self.projected_viewport_cache {
            if *cached_key == key {
                return std::sync::Arc::clone(viewport);
            }
        }

        let cells = self.get_visible_cells();
        let row_wrapped = std::sync::Arc::new(self.get_visible_row_wrapped());
        let provenance = if self.scroll_offset == 0 {
            std::sync::Arc::new(self.live_view_provenance(rows, cols))
        } else {
            self.visible_cells_cache
                .as_ref()
                .and_then(|(_, _, _, provenance)| provenance.as_ref())
                .map(std::sync::Arc::clone)
                .expect("scrolled visible cache includes projection provenance")
        };
        debug_assert_eq!(provenance.row_sources.len(), cells.len());
        debug_assert!(provenance.origin_spans.iter().all(|span| {
            span.view_row < cells.len()
                && span.view_col_start < span.view_col_end
                && span.view_col_end <= cells[span.view_row].len()
                && span.raw_row.is_tracked()
        }));
        let mut raw_span_index: Vec<_> = (0..provenance.origin_spans.len()).collect();
        raw_span_index.sort_unstable_by_key(|index| {
            let span = provenance.origin_spans[*index];
            (
                span.raw_row,
                span.raw_col_start,
                span.view_row,
                span.view_col_start,
            )
        });
        // Cell spans cover every non-empty raw row represented on a display
        // row, including a later raw-row suffix/prefix after reflow. Row
        // sources add the empty-line case without making structural padding
        // selectable. Sorting and deduplication keep lookup logarithmic and
        // storage proportional to row/span count rather than cell count.
        let mut raw_row_index: Vec<_> =
            provenance
                .origin_spans
                .iter()
                .map(|span| (span.raw_row, span.view_row))
                .chain(provenance.row_sources.iter().enumerate().filter_map(
                    |(view_row, source)| source.map(|source| (source.raw_row, view_row)),
                ))
                .collect();
        raw_row_index.sort_unstable();
        raw_row_index.dedup();

        let view_revision = self.next_projected_view_revision;
        if view_revision != 0 {
            self.next_projected_view_revision = view_revision.checked_add(1).unwrap_or(0);
        }
        let viewport = std::sync::Arc::new(ProjectedViewport {
            native_clusters: self.freeze_native_clusters(&provenance, cells.view()),
            unavailable: None,
            canvas_head: false,
            chat_rows: std::sync::Arc::new(Vec::new()),
            document_row_map: std::sync::Arc::new(Vec::new()),
            row_kinds: std::sync::Arc::new(vec![ProjectedRowKind::Raw; cells.len()]),
            cells,
            row_wrapped,
            provenance,
            raw_span_index: std::sync::Arc::new(raw_span_index),
            raw_row_index: std::sync::Arc::new(raw_row_index),
            source_revision: ProjectionSourceRevision {
                grid: self.grid_version,
                history: self.history_revision,
                row_identity: self.vt.screen.grid.identity_revision(),
                alternate_screen: self.vt.screen.use_alt_buffer,
            },
            view_revision,
            identity_fast_path: self.scroll_offset == 0,
            mode,
            scroll_offset: self.scroll_offset,
            policy_revision: 0,
            policy_ids: std::sync::Arc::from([]),
            block_spacing: false,
            document_rows: if self.vt.screen.use_alt_buffer {
                rows
            } else {
                self.scrollback.len().saturating_add(rows)
            },
            document_start: self.viewport_absolute_start(),
            top_padding: 0,
            effective_collapsed: std::sync::Arc::new(BTreeSet::new()),
            plan_revision: 0,
        });
        if view_revision != 0 {
            self.projected_viewport_cache = Some((key, std::sync::Arc::clone(&viewport)));
        }
        viewport
    }

    #[cfg(test)]
    fn materialize_projection_plan(
        &self,
        plan: &ProjectionPlan,
        requested_scroll_offset: usize,
        rows: usize,
        cols: usize,
    ) -> MaterializedProjection {
        self.materialize_projection_plan_with_margin(
            plan,
            requested_scroll_offset,
            rows,
            cols,
            false,
        )
    }

    fn materialize_projection_plan_with_margin(
        &self,
        plan: &ProjectionPlan,
        requested_scroll_offset: usize,
        rows: usize,
        cols: usize,
        canvas_head: bool,
    ) -> MaterializedProjection {
        let scroll_offset = requested_scroll_offset.min(plan.rows.len().saturating_sub(rows));
        let dock_start = plan.chat_dock_start.unwrap_or(plan.rows.len());
        let dock_rows = plan.rows.len().saturating_sub(dock_start).min(rows);
        let rows = rows.saturating_add(usize::from(canvas_head));
        let history_capacity = rows.saturating_sub(dock_rows);
        let visible_end = dock_start.saturating_sub(scroll_offset);
        let visible_start = visible_end.saturating_sub(history_capacity);
        // A short transcript grows down from a stable canvas origin. Free
        // space belongs after history (before the fixed Chat composer), not
        // above every completed block. Only the absent overscan row precedes
        // content when the document is at its beginning.
        let top_padding = usize::from(canvas_head && visible_end < history_capacity);
        let gap = rows
            .saturating_sub(top_padding + visible_end.saturating_sub(visible_start) + dock_rows);
        let visible_indices = (0..top_padding)
            .map(|_| None)
            .chain((visible_start..visible_end).map(Some))
            .chain((0..gap).map(|_| None))
            .chain((dock_start..plan.rows.len()).map(Some));
        let mut chat_rows = Vec::with_capacity(rows);
        let mut document_row_map = Vec::with_capacity(rows);

        let mut cells = Vec::with_capacity(rows);
        let mut row_wrapped = Vec::with_capacity(rows);
        let mut row_kinds = Vec::with_capacity(rows);
        let mut row_sources = Vec::with_capacity(rows);
        let mut origin_spans = Vec::new();
        let mut history_cache: HashMap<usize, Vec<TerminalCell>> = HashMap::new();
        for document_row in visible_indices {
            let Some(document_row) = document_row else {
                chat_rows.push(crate::chat_mode::ChatRow::default());
                document_row_map.push(None);
                cells.push(vec![TerminalCell::default(); cols]);
                row_wrapped.push(false);
                row_kinds.push(ProjectedRowKind::Padding);
                row_sources.push(None);
                continue;
            };
            #[cfg(test)]
            PROJECTION_MATERIALIZED_ROWS.with(|count| count.set(count.get() + 1));
            let planned = &plan.rows[document_row];
            chat_rows.push(
                plan.chat_rows
                    .get(document_row)
                    .copied()
                    .unwrap_or_default(),
            );
            document_row_map.push(Some(document_row));
            let view_row = cells.len();
            let mut line = vec![TerminalCell::default(); cols];
            if matches!(planned.kind, ProjectedRowKind::Raw) {
                for slice in &planned.raw_slices {
                    #[cfg(test)]
                    PROJECTION_MATERIALIZED_SLICES.with(|count| count.set(count.get() + 1));
                    let source = if slice.source.absolute_row < self.scrollback.len() {
                        history_cache
                            .entry(slice.source.absolute_row)
                            .or_insert_with(|| {
                                decompress_history_row(&self.scrollback[slice.source.absolute_row])
                            })
                            .as_slice()
                    } else {
                        let Some(grid_row) =
                            slice.source.absolute_row.checked_sub(self.scrollback.len())
                        else {
                            continue;
                        };
                        let Some(source) = (grid_row < self.vt.screen.grid.rows())
                            .then(|| &self.vt.screen.grid[grid_row])
                        else {
                            continue;
                        };
                        source
                    };
                    let source_end = slice.source.col_start.saturating_add(slice.len);
                    let view_end = slice.view_col_start.saturating_add(slice.len);
                    let Some(source_cells) = source.get(slice.source.col_start..source_end) else {
                        continue;
                    };
                    let Some(view_cells) = line.get_mut(slice.view_col_start..view_end) else {
                        continue;
                    };
                    view_cells.copy_from_slice(source_cells);
                    if slice.narrow_wide_body {
                        if let Some(cell) = line.get_mut(slice.view_col_start) {
                            cell.flags.set_wide(false);
                        }
                    }
                    if let Some(origin) = slice.origin {
                        origin_spans.push(OriginSpan {
                            view_row,
                            view_col_start: slice.view_col_start,
                            view_col_end: view_end,
                            raw_row: origin.row,
                            raw_col_start: origin.col_start,
                            raw_absolute_row: slice.source.absolute_row,
                        });
                    }
                }
            }
            cells.push(line);
            row_wrapped.push(planned.wrapped);
            row_kinds.push(planned.kind);
            row_sources.push(
                matches!(planned.kind, ProjectedRowKind::Raw)
                    .then_some(planned.row_source)
                    .flatten(),
            );
        }
        while cells.len() < rows {
            chat_rows.push(crate::chat_mode::ChatRow::default());
            document_row_map.push(None);
            cells.push(vec![TerminalCell::default(); cols]);
            row_wrapped.push(false);
            row_kinds.push(ProjectedRowKind::Padding);
            row_sources.push(None);
        }

        if !plan.chat_rows.is_empty() {
            // A wrap joins adjacent source document rows, never independent
            // viewport slices or host chrome. Keep the PTY's wrap flags intact.
            for (row, wrapped) in row_wrapped.iter_mut().enumerate() {
                let contiguous = document_row_map
                    .get(row)
                    .copied()
                    .flatten()
                    .zip(document_row_map.get(row + 1).copied().flatten())
                    .is_some_and(|(left, right)| left + 1 == right)
                    && matches!(row_kinds.get(row), Some(ProjectedRowKind::Raw))
                    && matches!(row_kinds.get(row + 1), Some(ProjectedRowKind::Raw));
                if !contiguous {
                    *wrapped = false;
                }
            }
        }

        let archived: Vec<_> = document_row_map
            .iter()
            .map(|document| {
                document
                    .and_then(|index| plan.rows[index].archived_file.map(|source| (index, source)))
            })
            .collect();
        let mut blocked_groups = BTreeSet::new();
        for (row, entry) in archived.iter().enumerate() {
            let Some((document, source)) = *entry else {
                continue;
            };
            // Raw provenance must still be consecutive after scroll clipping,
            // card insertion and collapse. A display neighbor is not enough.
            let successor = row_wrapped[row]
                && archived
                    .get(row + 1)
                    .copied()
                    .flatten()
                    .is_some_and(|(next, right)| {
                        next == document + 1
                            && right.group == source.group
                            && right.part == source.part + 1
                    });
            let clipped_start = source.part > 0
                && !row.checked_sub(1).is_some_and(|previous| {
                    row_wrapped[previous]
                        && archived[previous].is_some_and(|(left, _)| left + 1 == document)
                });
            let clipped_end = plan.rows[document].wrapped && !successor;
            if source.blocked || clipped_start || clipped_end {
                blocked_groups.insert(source.group);
            }
            row_wrapped[row] = successor;
        }
        let blocked_file_rows: Vec<_> = archived
            .iter()
            .map(|entry| entry.is_some_and(|(_, source)| blocked_groups.contains(&source.group)))
            .collect();

        // A live margin belongs to the physical departure and its actual
        // successor. Sliced or moved rows do not carry that raw boundary.
        let grid = &self.vt.screen.grid;
        let exact_live_row = |planned: &ProjectionPlanRow| {
            let [slice] = planned.raw_slices.as_slice() else {
                return None;
            };
            let row = slice
                .source
                .absolute_row
                .checked_sub(self.scrollback.len())?;
            let origin = slice.origin?;
            (planned.kind == ProjectedRowKind::Raw
                && row < grid.rows()
                && cols == grid.cols()
                && origin.row == grid.row_id(row)
                && origin.col_start == 0
                && slice.view_col_start == 0
                && slice.source.col_start == 0
                && slice.len == cols
                && !slice.narrow_wide_body)
                .then_some(row)
        };
        let margin_at = |row: usize| {
            if !row_wrapped[row] {
                return None;
            }
            if let Some((_, source)) = archived[row] {
                if blocked_file_rows[row] {
                    return None;
                }
                return if source.synthetic_gap {
                    Some(WrapMargin::SyntheticGap)
                } else {
                    cells[row]
                        .last()
                        .is_some_and(TerminalCell::is_written_space)
                        .then_some(WrapMargin::WrittenSpace)
                };
            }
            let [Some(left), Some(right)] = document_row_map.get(row..row + 2)? else {
                return None;
            };
            let left_row = exact_live_row(&plan.rows[*left])?;
            (*right == *left + 1 && exact_live_row(&plan.rows[*right]) == Some(left_row + 1))
                .then(|| grid.wrap_margin(left_row))
        };
        let wrap_margins = (0..cells.len())
            .map(|row| margin_at(row).unwrap_or_default())
            .collect();

        MaterializedProjection {
            chat_rows: if plan.chat_rows.is_empty() {
                Vec::new()
            } else {
                chat_rows
            },
            document_row_map,
            cells,
            row_wrapped,
            wrap_margins,
            blocked_file_rows,
            row_kinds,
            provenance: ProjectedProvenance {
                origin_spans,
                row_sources,
            },
            scroll_offset,
            document_start: visible_start,
            top_padding,
        }
    }

    fn projection_indexes(
        provenance: &ProjectedProvenance,
    ) -> (Vec<usize>, Vec<(RawRowId, usize)>) {
        let mut raw_span_index: Vec<_> = (0..provenance.origin_spans.len()).collect();
        raw_span_index.sort_unstable_by_key(|index| {
            let span = provenance.origin_spans[*index];
            (
                span.raw_row,
                span.raw_col_start,
                span.view_row,
                span.view_col_start,
            )
        });
        let mut raw_row_index: Vec<_> =
            provenance
                .origin_spans
                .iter()
                .map(|span| (span.raw_row, span.view_row))
                .chain(provenance.row_sources.iter().enumerate().filter_map(
                    |(view_row, source)| source.map(|source| (source.raw_row, view_row)),
                ))
                .collect();
        raw_row_index.sort_unstable();
        raw_row_index.dedup();
        (raw_span_index, raw_row_index)
    }

    /// Materialize a viewport from a session-owned projection policy. Empty,
    /// stale, alternate-screen, and Block-disabled policies share the legacy
    /// P0 cell Arc; active collapses decode only raw rows referenced by the
    /// requested projected viewport slice.
    #[allow(dead_code)] // Session/UI wiring lands in the next slice.
    pub(crate) fn set_projection_display_rows(&mut self, rows: Option<usize>) -> bool {
        let rows = rows.map(|rows| rows.clamp(1, self.vt.screen.grid.rows()));
        if self.projection_display_rows == rows {
            return false;
        }
        self.projection_display_rows = rows;
        self.projected_viewport_cache = None;
        self.projection_material_failure = None;
        true
    }

    fn projection_display_rows(&self) -> usize {
        self.projection_display_rows
            .unwrap_or(self.vt.screen.grid.rows())
            .clamp(1, self.vt.screen.grid.rows())
    }

    fn projection_viewport_key(
        &self,
        policy: &ProjectionPolicy,
        view_scroll_offset: usize,
    ) -> ProjectedViewportCacheKey {
        let rows = self.projection_display_rows();
        let cols = self.vt.screen.grid.cols().max(1);
        ProjectedViewportCacheKey {
            canvas_head: false,
            cursor: self.frame_cursor(),
            grid_version: self.grid_version,
            history_revision: self.history_revision,
            row_identity_revision: self.vt.screen.grid.identity_revision(),
            scroll_offset: self.scroll_offset,
            rows,
            cols,
            use_alt_buffer: self.vt.screen.use_alt_buffer,
            mode: ProjectionMode::Transformed,
            policy_revision: policy.revision(),
            policy_ids: policy.ids(),
            block_spacing: policy.block_spacing,
            retain_identity_canvas: policy.retain_identity_canvas,
            inline_scope_floor: policy.inline_scope_floor,
            spacing_boundaries: self.block_spacing_boundaries(policy.block_spacing),
            chrome_boundaries: self.native_chrome_boundaries(policy),
            chrome_tail_rows: self.native_chrome_tail_rows(policy),
            view_scroll_offset,
            chat: self.chat_plan_key(policy),
        }
    }

    /// Planning, preflight and scroll ownership must agree on when the
    /// requested view falls back to the raw terminal grid.
    #[inline]
    fn projection_is_transformed(&self, block_mode: bool, policy: &ProjectionPolicy) -> bool {
        block_mode
            && !self.vt.screen.use_alt_buffer
            && !policy.is_identity()
            && (!policy.chat || self.chat_plan_key(policy).is_some())
    }

    #[allow(dead_code)] // Legacy unmargined API retained for host compatibility and parity tests.
    pub fn get_projected_viewport_with_policy(
        &mut self,
        block_mode: bool,
        policy: &ProjectionPolicy,
        view_scroll_offset: usize,
    ) -> std::sync::Arc<ProjectedViewport> {
        self.projected_viewport_with_policy_margin(block_mode, policy, view_scroll_offset, false)
    }

    fn projected_viewport_with_policy_margin(
        &mut self,
        block_mode: bool,
        policy: &ProjectionPolicy,
        view_scroll_offset: usize,
        canvas_head: bool,
    ) -> std::sync::Arc<ProjectedViewport> {
        let scoped_policy = self.inline_cli_projection_policy();
        let policy = scoped_policy.as_ref().unwrap_or(policy);
        let block_mode = block_mode || scoped_policy.is_some();
        let eligibility = self.cached_projection_preflight(block_mode, policy);
        if let Err(reason) = eligibility {
            return self.unavailable_viewport(reason);
        }
        // Only an explicitly requested policy frame may recover active state;
        // auxiliary raw getters cannot undo a failed scoped/chat projection.
        self.projection_failure = None;

        if !self.projection_is_transformed(block_mode, policy) {
            return self.get_projected_viewport(block_mode);
        }

        let rows = self.projection_display_rows();
        let cols = self.vt.screen.grid.row_len().max(1);
        let mut cache_key = self.projection_viewport_key(policy, view_scroll_offset);
        cache_key.canvas_head = canvas_head;
        if let Some((failed_key, reason)) = &self.projection_material_failure {
            if failed_key == &cache_key {
                return self.unavailable_viewport(*reason);
            }
        }
        if let Some((cached_key, viewport)) = &self.projected_viewport_cache {
            if *cached_key == cache_key {
                let viewport = std::sync::Arc::clone(viewport);
                self.enter_transformed_selection_space(viewport.plan_revision);
                return viewport;
            }
        }

        let checked = match self.checked_collapsed_projection_plan(cols, policy) {
            Ok(plan) => plan,
            Err(reason) => {
                return self.unavailable_viewport(reason);
            }
        };
        let Some(plan) = checked else {
            return self.get_projected_viewport(true);
        };
        self.enter_transformed_selection_space(plan.plan_revision);

        let document_rows = plan.rows.len();
        let effective_collapsed = std::sync::Arc::new(plan.effective_collapsed.clone());
        let materialized = match self.checked_materialize_projection(
            plan.as_ref(),
            view_scroll_offset,
            rows,
            cols,
            canvas_head,
        ) {
            Ok(materialized) => materialized,
            Err(reason) => {
                self.projection_material_failure = Some((cache_key, reason));
                return self.unavailable_viewport(reason);
            }
        };
        let (raw_span_index, raw_row_index) = Self::projection_indexes(&materialized.provenance);
        let view_revision = self.next_projected_view_revision;
        if view_revision != 0 {
            self.next_projected_view_revision = view_revision.checked_add(1).unwrap_or(0);
        }
        let viewport = std::sync::Arc::new(ProjectedViewport {
            native_clusters: self.freeze_native_clusters(
                &materialized.provenance,
                RowView::Materialized(&materialized.cells),
            ),
            unavailable: None,
            canvas_head,
            cells: std::sync::Arc::new(
                VisibleRows::materialized_with_wrap_margins(
                    materialized.cells,
                    materialized.wrap_margins,
                )
                .with_blocked_file_rows(materialized.blocked_file_rows),
            ),
            row_wrapped: std::sync::Arc::new(materialized.row_wrapped),
            chat_rows: std::sync::Arc::new(materialized.chat_rows),
            document_row_map: std::sync::Arc::new(materialized.document_row_map),
            row_kinds: std::sync::Arc::new(materialized.row_kinds),
            provenance: std::sync::Arc::new(materialized.provenance),
            raw_span_index: std::sync::Arc::new(raw_span_index),
            raw_row_index: std::sync::Arc::new(raw_row_index),
            source_revision: ProjectionSourceRevision {
                grid: self.grid_version,
                history: self.history_revision,
                row_identity: self.vt.screen.grid.identity_revision(),
                alternate_screen: self.vt.screen.use_alt_buffer,
            },
            view_revision,
            identity_fast_path: false,
            mode: ProjectionMode::Transformed,
            scroll_offset: materialized.scroll_offset,
            policy_revision: policy.revision(),
            policy_ids: std::sync::Arc::from(policy.collapsed_zone_ids().collect::<Vec<_>>()),
            block_spacing: policy.block_spacing,
            document_rows,
            document_start: materialized.document_start,
            top_padding: materialized.top_padding,
            effective_collapsed,
            plan_revision: plan.plan_revision,
        });
        if view_revision != 0 {
            self.projected_viewport_cache = Some((cache_key, std::sync::Arc::clone(&viewport)));
        }
        viewport
    }

    /// Retain one real history row above a native Block/Chat viewport. The
    /// dock and terminal dimensions are unchanged, and every margin cell uses
    /// the same provenance mapping as ordinary visible rows. The session calls
    /// this only after a source/whole-row change, never for a fractional frame.
    pub fn canvas_viewport(
        &mut self,
        viewport: &std::sync::Arc<ProjectedViewport>,
        policy: &ProjectionPolicy,
    ) -> std::sync::Arc<ProjectedViewport> {
        if let Some(reason) = viewport.unavailable() {
            return self.unavailable_viewport(reason);
        }

        let scoped_policy = self.inline_cli_projection_policy();
        let policy = scoped_policy.as_ref().unwrap_or(policy);

        if viewport.canvas_head || self.vt.screen.use_alt_buffer {
            return std::sync::Arc::clone(viewport);
        }
        let cols = self.vt.screen.grid.row_len().max(1);
        if viewport.mode != ProjectionMode::Transformed {
            // Keep one genuine predecessor row for fractional native scrolling.
            // The child PTY retains its exact grid dimensions and cursor space.
            let offset = self.scroll_offset;
            let active_cache = self.projected_viewport_cache.clone();
            let predecessor = (offset < viewport.max_scroll_offset()).then(|| {
                self.scroll_offset = offset + 1;
                let previous =
                    self.get_projected_viewport(viewport.mode == ProjectionMode::Identity);
                self.scroll_offset = offset;
                previous
            });
            if let Some(reason) = predecessor.as_ref().and_then(|p| p.unavailable()) {
                return self.unavailable_viewport(reason);
            }
            // The temporary predecessor is not the current interaction frame.
            self.projected_viewport_cache = active_cache;
            let mut canvas = viewport.as_ref().clone();
            let mut cells = Vec::with_capacity(viewport.cells.len() + 1);
            cells.push(
                predecessor
                    .as_ref()
                    .map_or_else(|| self.blank_line(cols), |p| p.cells[0].to_vec()),
            );
            cells.extend(viewport.cells.iter().map(<[_]>::to_vec));
            let mut provenance = ProjectedProvenance {
                origin_spans: Vec::new(),
                row_sources: vec![predecessor
                    .as_ref()
                    .and_then(|p| p.provenance.row_sources[0])],
            };
            if let Some(previous) = &predecessor {
                provenance.origin_spans.extend(
                    previous
                        .provenance
                        .origin_spans
                        .iter()
                        .filter(|span| span.view_row == 0)
                        .copied(),
                );
            }
            provenance
                .row_sources
                .extend(viewport.provenance.row_sources.iter().copied());
            provenance
                .origin_spans
                .extend(
                    viewport
                        .provenance
                        .origin_spans
                        .iter()
                        .map(|span| OriginSpan {
                            view_row: span.view_row + 1,
                            ..*span
                        }),
                );
            let (spans, rows) = Self::projection_indexes(&provenance);
            let wrap_margins = if viewport.wrap_margins().is_empty() {
                Vec::new()
            } else {
                std::iter::once(WrapMargin::Unknown)
                    .chain(viewport.wrap_margins().iter().copied())
                    .collect()
            };
            let mut wrapped = vec![predecessor.as_ref().is_some_and(|p| p.row_wrapped[0])];
            wrapped.extend(viewport.row_wrapped.iter().copied());
            let mut blocked = vec![predecessor
                .as_ref()
                .is_some_and(|snapshot| snapshot.blocked_file_rows().first() == Some(&true))];
            blocked.extend(
                (0..viewport.cells.len())
                    .map(|row| viewport.blocked_file_rows().get(row) == Some(&true)),
            );
            canvas.cells = std::sync::Arc::new(
                VisibleRows::materialized_with_wrap_margins(cells, wrap_margins)
                    .with_history_links(wrapped.clone(), blocked),
            );
            canvas.row_wrapped = std::sync::Arc::new(wrapped);
            canvas.row_kinds = std::sync::Arc::new(vec![ProjectedRowKind::Raw; canvas.cells.len()]);
            canvas.native_clusters = self.freeze_native_clusters(&provenance, canvas.row_view());
            canvas.provenance = std::sync::Arc::new(provenance);
            canvas.raw_span_index = std::sync::Arc::new(spans);
            canvas.raw_row_index = std::sync::Arc::new(rows);
            canvas.document_start = viewport
                .document_start
                .saturating_sub(usize::from(predecessor.is_some()));
            canvas.top_padding = usize::from(predecessor.is_none());
            canvas.canvas_head = true;
            canvas.identity_fast_path = false;
            return std::sync::Arc::new(canvas);
        }
        let checked = match self.checked_collapsed_projection_plan(cols, policy) {
            Ok(plan) => plan,
            Err(reason) => {
                return self.unavailable_viewport(reason);
            }
        };
        let Some(plan) = checked else {
            return std::sync::Arc::clone(viewport);
        };
        let materialized = match self.checked_materialize_projection(
            &plan,
            viewport.scroll_offset,
            self.projection_display_rows(),
            cols,
            true,
        ) {
            Ok(materialized) => materialized,
            Err(reason) => {
                self.projection_material_failure = Some((
                    self.projection_viewport_key(policy, viewport.scroll_offset),
                    reason,
                ));
                return self.unavailable_viewport(reason);
            }
        };
        let (raw_span_index, raw_row_index) = Self::projection_indexes(&materialized.provenance);
        let mut canvas = viewport.as_ref().clone();
        canvas.cells = std::sync::Arc::new(
            VisibleRows::materialized_with_wrap_margins(
                materialized.cells,
                materialized.wrap_margins,
            )
            .with_blocked_file_rows(materialized.blocked_file_rows),
        );
        canvas.row_wrapped = std::sync::Arc::new(materialized.row_wrapped);
        canvas.row_kinds = std::sync::Arc::new(materialized.row_kinds);
        canvas.chat_rows = std::sync::Arc::new(materialized.chat_rows);
        canvas.document_row_map = std::sync::Arc::new(materialized.document_row_map);
        canvas.native_clusters =
            self.freeze_native_clusters(&materialized.provenance, canvas.row_view());
        canvas.provenance = std::sync::Arc::new(materialized.provenance);
        canvas.raw_span_index = std::sync::Arc::new(raw_span_index);
        canvas.raw_row_index = std::sync::Arc::new(raw_row_index);
        canvas.document_start = materialized.document_start;
        canvas.top_padding = materialized.top_padding;
        canvas.canvas_head = true;
        std::sync::Arc::new(canvas)
    }

    /// Enter projected-document coordinates. Raw selections cannot describe
    /// a transformed document. A projected selection survives ordinary cell
    /// updates and viewport scrolling only while its exact plan is retained.
    fn enter_transformed_selection_space(&mut self, plan_revision: u64) {
        self.selection = None;
        if plan_revision == 0
            || self
                .projected_selection
                .as_ref()
                .is_some_and(|selection| selection.plan_revision != plan_revision)
        {
            self.projected_selection = None;
        }
    }

    fn projected_top_anchor(viewport: &ProjectedViewport) -> Option<ProjectedTopAnchor> {
        let view_row = viewport.top_padding.max(usize::from(viewport.canvas_head));
        match viewport.row_kinds.get(view_row).copied()? {
            ProjectedRowKind::Padding => None,
            ProjectedRowKind::BlockChrome { boundary, line } => {
                Some(ProjectedTopAnchor::Chrome { boundary, line })
            }
            ProjectedRowKind::BlockSpacer { next } => Some(ProjectedTopAnchor::Spacer { next }),
            ProjectedRowKind::CollapsedSummary {
                key, hidden_range, ..
            } => Some(ProjectedTopAnchor::Summary {
                zone_id: key.zone_id,
                hidden_range,
            }),
            ProjectedRowKind::Raw => viewport
                .provenance
                .origin_spans
                .iter()
                .filter(|span| span.view_row == view_row)
                .min_by_key(|span| span.view_col_start)
                .map(|span| {
                    ProjectedTopAnchor::RawCell(RawCellOrigin {
                        row: span.raw_row,
                        col: span.raw_col_start,
                    })
                })
                .or_else(|| {
                    viewport
                        .provenance
                        .row_sources
                        .get(view_row)
                        .copied()
                        .flatten()
                        .map(|source| ProjectedTopAnchor::RawRow(source.raw_row))
                }),
        }
    }

    fn retained_absolute_for_raw(&self, raw_row: RawRowId) -> Option<usize> {
        self.scrollback
            .iter()
            .position(|line| line.raw_row_id() == raw_row)
            .or_else(|| {
                self.vt
                    .screen
                    .grid
                    .row_ids()
                    .iter()
                    .position(|row| *row == raw_row)
                    .map(|grid_row| self.scrollback.len() + grid_row)
            })
    }

    fn restore_identity_scroll_from_projection(&mut self, state: &ProjectionViewState) {
        if state.follow_bottom {
            self.scroll_offset = 0;
            return;
        }
        let raw_row = match state.top_anchor {
            Some(ProjectedTopAnchor::RawCell(origin)) => Some(origin.row),
            Some(ProjectedTopAnchor::RawRow(row)) => Some(row),
            Some(ProjectedTopAnchor::Spacer { next }) => Some(next),
            Some(ProjectedTopAnchor::Chrome { boundary, .. }) => Some(boundary.next),
            Some(ProjectedTopAnchor::Summary { hidden_range, .. }) => Some(hidden_range.start.row),
            None => None,
        };
        let Some(absolute) = raw_row.and_then(|row| self.retained_absolute_for_raw(row)) else {
            self.scroll_offset = self.scroll_offset.min(self.scrollback.len());
            return;
        };
        let desired_start = absolute.min(self.scrollback.len());
        self.scroll_offset = self.scrollback.len().saturating_sub(desired_start);
    }

    /// Resolve a session-owned projected scroll state against the current
    /// document. Rebuilds preserve the top raw/synthetic anchor while a view
    /// at offset zero continues following the bottom.
    #[allow(dead_code)] // Session wiring lands in the next slice.
    pub fn get_projected_viewport_with_state(
        &mut self,
        block_mode: bool,
        policy: &ProjectionPolicy,
        state: &mut ProjectionViewState,
    ) -> std::sync::Arc<ProjectedViewport> {
        self.projected_viewport_with_state_margin(block_mode, policy, state, false)
    }

    /// Materialize the native canvas and its genuine predecessor in one pass.
    /// Callers retain the raw-grid fallback for alternate and passthrough views.
    pub(crate) fn get_canvas_viewport_with_state(
        &mut self,
        block_mode: bool,
        policy: &ProjectionPolicy,
        state: &mut ProjectionViewState,
    ) -> std::sync::Arc<ProjectedViewport> {
        self.projected_viewport_with_state_margin(block_mode, policy, state, true)
    }

    fn projected_viewport_with_state_margin(
        &mut self,
        block_mode: bool,
        policy: &ProjectionPolicy,
        state: &mut ProjectionViewState,
        canvas_head: bool,
    ) -> std::sync::Arc<ProjectedViewport> {
        let requested_offset = state.offset_from_bottom;
        let scoped_policy = self.inline_cli_projection_policy();
        let policy = scoped_policy.as_ref().unwrap_or(policy);
        let block_mode = block_mode || scoped_policy.is_some();
        let transformed = self.projection_is_transformed(block_mode, policy);
        // Publish the active reader before the next PTY batch. In particular,
        // a scoped CLI transcript leaves the legacy scroll_offset at zero.
        // Preserve primary ownership while an alternate screen is displayed.
        if !self.vt.screen.use_alt_buffer {
            self.projected_saved_lines_held =
                (transformed && state.offset_from_bottom > 0) || state.reading_hold;
            if transformed {
                // Apply a deferred request only when the projected reader
                // explicitly returns live, before building its new plan.
                self.settle_pending_saved_line_purge();
            }
        }
        if transformed {
            let mut request_key = self.projection_viewport_key(policy, state.offset_from_bottom);
            request_key.canvas_head = canvas_head;
            if let Some((failed, reason)) = &self.projection_material_failure {
                if failed == &request_key {
                    let reason = *reason;
                    state.invalidate_unavailable();
                    return self.unavailable_viewport(reason);
                }
            }
        }
        let eligibility = self.cached_projection_preflight(block_mode, policy);
        if let Err(reason) = eligibility {
            state.invalidate_unavailable();
            return self.unavailable_viewport(reason);
        }
        // Only an explicitly requested policy frame may recover active state;
        // auxiliary raw getters cannot undo a failed scoped/chat projection.
        self.projection_failure = None;

        if !block_mode
            || self.vt.screen.use_alt_buffer
            || (policy.chat && self.chat_plan_key(policy).is_none())
        {
            self.projected_selection = None;
            if policy.chat && self.vt.screen.use_alt_buffer {
                // Alternate rows belong to the foreground program. They must
                // not replace the primary transcript's retained row anchor.
                return self.get_projected_viewport(block_mode);
            }
            if policy.chat && !self.vt.screen.use_alt_buffer {
                // D and the next A/B can arrive in different reads. Park a
                // reader's raw history anchor through that native interval;
                // otherwise the display jumps to the live grid and the next
                // Chat plan inherits the wrong reading position. This does
                // not constrain a Running primary-screen takeover or alt app.
                if self.chat_surface() == crate::chat_mode::ChatSurface::Passthrough
                    && state.last_plan_key.is_some()
                {
                    self.restore_identity_scroll_from_projection(state);
                }
                // A primary-screen takeover may rewrite formerly completed
                // rows. Never revive their old right-alignment plan afterward.
                self.projection_plan_cache = None;
                state.last_plan_key = None;
            }
            if state.reading_hold
                && self.scroll_offset == 0
                && state.held_history_revision != self.history_revision
            {
                self.restore_identity_scroll_from_projection(state);
            }
            let viewport = self.get_projected_viewport(block_mode);
            if state.reading_hold {
                state.top_anchor = Self::projected_top_anchor(&viewport);
                state.held_history_revision = self.history_revision;
            }
            return viewport;
        }
        if policy.is_identity() {
            if state.last_plan_key.is_some() {
                self.restore_identity_scroll_from_projection(state);
                state.last_plan_key = None;
            }
            // At a positive offset terminal ingestion already preserves the raw
            // viewport. Only the zero-offset transition needs explicit pinning.
            if state.reading_hold
                && self.scroll_offset == 0
                && state.held_history_revision != self.history_revision
            {
                self.restore_identity_scroll_from_projection(state);
            }
            let viewport = self.get_projected_viewport(true);
            if state.reading_hold {
                state.top_anchor = Self::projected_top_anchor(&viewport);
                state.held_history_revision = self.history_revision;
            }
            return viewport;
        }

        let cols = self.vt.screen.grid.row_len().max(1);
        if state.last_plan_key.is_none() && self.scroll_offset > 0 {
            let identity = self.get_projected_viewport(true);
            state.top_anchor = Self::projected_top_anchor(&identity);
            state.follow_bottom = false;
        }
        let plan_key = self.projection_plan_cache_key(cols, policy);
        let checked = match self.checked_collapsed_projection_plan(cols, policy) {
            Ok(plan) => plan,
            Err(reason) => {
                state.invalidate_unavailable();
                return self.unavailable_viewport(reason);
            }
        };
        let Some(plan) = checked else {
            if state.last_plan_key.is_some() {
                self.restore_identity_scroll_from_projection(state);
                state.last_plan_key = None;
            }
            return self.get_projected_viewport(true);
        };

        let display_rows = self.projection_display_rows();
        if state.last_plan_key.as_ref() != Some(&plan_key)
            || state.last_viewport_rows != Some(display_rows)
        {
            self.reanchor_projected_selection(&plan);
            let max_start = plan.rows.len().saturating_sub(display_rows);
            if state.follow_bottom {
                state.offset_from_bottom = 0;
            } else if let Some(target) = state
                .top_anchor
                .and_then(|anchor| plan.document_row_for_anchor(anchor))
            {
                state.offset_from_bottom = max_start.saturating_sub(target.min(max_start));
            } else {
                state.offset_from_bottom = state.offset_from_bottom.min(max_start);
            }
        }

        let viewport = self.projected_viewport_with_policy_margin(
            true,
            policy,
            state.offset_from_bottom,
            canvas_head,
        );
        if viewport.unavailable().is_some() {
            // Admission may have clamped a candidate offset. A failed frame
            // must not commit that navigation change or retry at the bottom.
            state.offset_from_bottom = requested_offset;
            state.invalidate_unavailable();
            if let Some((key, _)) = &mut self.projection_material_failure {
                key.view_scroll_offset = requested_offset;
            }
            return viewport;
        }
        state.offset_from_bottom = viewport.scroll_offset();
        state.follow_bottom = state.offset_from_bottom == 0 && !state.reading_hold;
        state.top_anchor = (!state.follow_bottom)
            .then(|| Self::projected_top_anchor(&viewport))
            .flatten();
        state.last_plan_key = Some(plan_key);
        state.last_viewport_rows = Some(display_rows);
        viewport
    }

    pub fn locate_raw_cell_in_projection(
        &self,
        projection: &ProjectedViewport,
        origin: RawCellOrigin,
    ) -> ProjectedRawCellLocation {
        if !self.projection_interaction_allowed(projection) {
            return ProjectedRawCellLocation::Unmapped;
        }

        if let Some(cell) = projection.raw_to_view(origin) {
            return ProjectedRawCellLocation::Visible(cell);
        }
        if projection.mode() != ProjectionMode::Transformed {
            return if self.retained_absolute_for_raw(origin.row).is_some() {
                ProjectedRawCellLocation::Retained
            } else {
                ProjectedRawCellLocation::Unmapped
            };
        }
        let Some((key, plan)) = self.projection_plan_cache.as_ref() else {
            return ProjectedRawCellLocation::Unmapped;
        };
        if !self.projection_plan_key_matches_current_source(key) {
            return ProjectedRawCellLocation::Unmapped;
        }
        if let Some(summary_row) = plan.summary_owning_raw_cell(origin) {
            if let ProjectedRowKind::CollapsedSummary { key, .. } = plan.rows[summary_row].kind {
                return ProjectedRawCellLocation::Hidden {
                    zone_id: key.zone_id,
                };
            }
        }
        if plan.raw_cell_document_row(origin).is_some()
            || plan.raw_row_document_row(origin.row).is_some()
        {
            ProjectedRawCellLocation::Retained
        } else {
            ProjectedRawCellLocation::Unmapped
        }
    }

    /// Resolve scrollbar markers against the same complete document as the
    /// viewport. Looking up retained absolute rows is O(1) per marker; adding
    /// spacer rows must not hide every failure/bookmark marker in normal mode.
    pub fn projected_marker_fractions(
        &self,
        projection: &ProjectedViewport,
        absolute_rows: &[usize],
    ) -> Vec<f32> {
        if !self.projection_interaction_allowed(projection) {
            return Vec::new();
        }

        if projection.mode() != ProjectionMode::Transformed {
            return crate::block_mode::marker_fractions(absolute_rows, projection.document_rows());
        }
        let Some((key, plan)) = &self.projection_plan_cache else {
            return Vec::new();
        };
        if plan.plan_revision != projection.plan_revision
            || !self.projection_plan_key_matches_current_source(key)
        {
            return Vec::new();
        }
        absolute_rows
            .iter()
            .filter_map(|absolute| {
                let row = plan.raw_rows.get(*absolute)?.first_view_row?;
                Some(row as f32 / plan.rows.len().max(1) as f32)
            })
            .collect()
    }

    /// Move a transformed view to a retained raw cell without changing the
    /// collapse policy. Callers explicitly expand a hidden owner first, then
    /// invoke this method to reveal and highlight the same stable raw match.
    pub fn reveal_raw_cell_in_projection(
        &mut self,
        policy: &ProjectionPolicy,
        state: &mut ProjectionViewState,
        origin: RawCellOrigin,
    ) -> bool {
        let scoped_policy = self.inline_cli_projection_policy();
        let policy = scoped_policy.as_ref().unwrap_or(policy);

        if policy.is_identity() || self.vt.screen.use_alt_buffer {
            let Some(absolute) = self.retained_absolute_for_raw(origin.row) else {
                return false;
            };
            self.reveal_buffer_row(absolute);
            return true;
        }
        let cols = self.vt.screen.grid.row_len().max(1);
        let plan_key = self.projection_plan_cache_key(cols, policy);
        let checked = match self.checked_collapsed_projection_plan(cols, policy) {
            Ok(plan) => plan,
            Err(_reason) => {
                return false;
            }
        };
        let Some(plan) = checked else {
            // A requested transform can be ineffective (no OSC partitions,
            // one prompt, or every boundary ambiguous). Search/navigation
            // must still reveal raw history through the identity projection.
            let Some(absolute) = self.retained_absolute_for_raw(origin.row) else {
                return false;
            };
            state.last_plan_key = None;
            self.reveal_buffer_row(absolute);
            return true;
        };
        let Some(target) = plan
            .raw_cell_document_row(origin)
            .or_else(|| plan.raw_row_document_row(origin.row))
        else {
            return false;
        };
        let max_start = plan
            .rows
            .len()
            .saturating_sub(self.projection_display_rows());
        state.offset_from_bottom = max_start.saturating_sub(target.min(max_start));
        state.follow_bottom = false;
        state.top_anchor = Some(ProjectedTopAnchor::RawCell(origin));
        state.last_plan_key = Some(plan_key);
        true
    }

    /// Reveal one effective collapsed summary without mutating the projection
    /// policy. This gives block navigation a stable destination even though
    /// every raw cell owned by the block is intentionally hidden.
    #[allow(dead_code)] // Public navigation hook; UI wiring lands separately.
    pub fn reveal_collapsed_summary(
        &mut self,
        policy: &ProjectionPolicy,
        state: &mut ProjectionViewState,
        zone_id: u64,
    ) -> bool {
        let scoped_policy = self.inline_cli_projection_policy();
        let policy = scoped_policy.as_ref().unwrap_or(policy);

        if policy.is_identity() || self.vt.screen.use_alt_buffer {
            return false;
        }
        let cols = self.vt.screen.grid.row_len().max(1);
        let plan_key = self.projection_plan_cache_key(cols, policy);
        let checked = match self.checked_collapsed_projection_plan(cols, policy) {
            Ok(plan) => plan,
            Err(_reason) => {
                return false;
            }
        };
        let Some(plan) = checked else {
            return false;
        };
        let Some(summary_row) = plan.summary_row(zone_id) else {
            return false;
        };
        let ProjectedRowKind::CollapsedSummary {
            key, hidden_range, ..
        } = plan.rows[summary_row].kind
        else {
            return false;
        };
        if key.zone_id != zone_id || key.policy_revision != policy.revision() {
            return false;
        }

        let max_start = plan
            .rows
            .len()
            .saturating_sub(self.projection_display_rows());
        state.offset_from_bottom = max_start.saturating_sub(summary_row.min(max_start));
        state.follow_bottom = false;
        state.top_anchor = Some(ProjectedTopAnchor::Summary {
            zone_id,
            hidden_range,
        });
        state.last_plan_key = Some(plan_key);
        true
    }

    fn frame_cursor(&self) -> jterm_engine::frame::Cursor {
        // A host can temporarily retain an out-of-grid cursor during layout
        // changes. Frames require physical bounds: hide that paint cursor and
        // clamp its metadata without changing the terminal's protocol state.
        let in_bounds = self.vt.screen.cursor_row < self.vt.screen.grid.rows()
            && self.vt.screen.cursor_col < self.vt.screen.grid.cols();
        jterm_engine::frame::Cursor {
            row: self
                .vt
                .screen
                .cursor_row
                .min(self.vt.screen.grid.rows() - 1),
            col: self
                .vt
                .screen
                .cursor_col
                .min(self.vt.screen.grid.cols() - 1),
            pending_wrap: self.vt.screen.pending_wrap,
            visible: self.cursor_enabled() && in_bounds,
            shape: self.vt.screen.cursor_shape,
        }
    }

    /// Cache immutable raw paint rows; history reflow remains host-owned.
    /// Sharing compares cell contents rather than trusting dirty-row stamps,
    /// so buffer replacement and cursor-only batches cannot corrupt held frames.
    pub fn get_visible_cells(&mut self) -> std::sync::Arc<VisibleRows> {
        if let Some(reason) = self.projection_failure {
            return self.unavailable_viewport(reason).cells.clone();
        }
        if let Err(reason) = self.cached_raw_preflight(
            self.vt.screen.grid.rows(),
            self.vt.screen.grid.cols().max(1),
        ) {
            return self.unavailable_viewport(reason).cells.clone();
        }

        use jterm_engine::frame::{Limits, Row, Screen, Stamp};
        if self.vt.screen.use_alt_buffer {
            self.scroll_offset = 0;
        }
        let cursor = self.frame_cursor();
        if let Some((version, offset, cells, _)) = &self.visible_cells_cache {
            let cursor_matches = cells
                .raw_frame()
                .is_none_or(|frame| frame.cursor() == cursor);
            if *version == self.grid_version && *offset == self.scroll_offset && cursor_matches {
                return cells.clone();
            }
        }
        let rows = self.vt.screen.grid.rows();
        let cols = self.vt.screen.grid.cols();
        let (cells, provenance) = if self.scroll_offset == 0 {
            let old = self
                .visible_cells_cache
                .as_ref()
                .and_then(|(_, _, rows, _)| rows.raw_frame());
            let screen = if self.vt.screen.use_alt_buffer {
                Screen::Alternate
            } else {
                Screen::Primary
            };
            let same_layout = old.is_some_and(|f| {
                f.cols() == cols && f.rows().len() == rows && f.stamp().screen == screen
            });
            self.frame_revision = self
                .frame_revision
                .checked_add(1)
                .expect("frame revision exhausted");
            if !same_layout {
                self.frame_layout = self
                    .frame_layout
                    .checked_add(1)
                    .expect("frame layout exhausted");
            }
            let shared_rows = self
                .vt
                .screen
                .grid
                .iter()
                .enumerate()
                .map(|(index, cells)| {
                    let shared = old.filter(|f| {
                        f.rows()
                            .get(index)
                            .is_some_and(|r| r.cells.as_ref() == cells)
                    });
                    Row {
                        cells: shared.map_or_else(
                            || std::sync::Arc::from(cells),
                            |old| old.rows()[index].cells.clone(),
                        ),
                        wrapped: self.vt.screen.grid.row_wrapped[index],
                    }
                })
                .collect::<Vec<_>>();
            let frame = jterm_engine::frame::CellFrame::new(
                Stamp {
                    // This is a terminal-local paint stream, not a transport epoch.
                    epoch: 1,
                    revision: self.frame_revision,
                    layout: self.frame_layout,
                    screen,
                },
                cols,
                shared_rows.into(),
                cursor,
                Limits {
                    max_rows: MAX_TERMINAL_ROWS,
                    max_cols: MAX_TERMINAL_COLS,
                    max_cells: MAX_TERMINAL_ROWS * MAX_TERMINAL_COLS,
                },
            )
            .expect("terminal dimensions and cursor satisfy frame bounds");
            let wrap_margins = (0..rows)
                .map(|row| self.vt.screen.grid.wrap_margin(row))
                .collect();
            (VisibleRows::raw(frame, wrap_margins), None)
        } else {
            let (cells, spans) = self.materialize_scrolled_viewport(rows, cols);
            (cells, Some(std::sync::Arc::new(spans)))
        };
        let cells = std::sync::Arc::new(cells);
        self.visible_cells_cache = Some((
            self.grid_version,
            self.scroll_offset,
            cells.clone(),
            provenance,
        ));
        cells
    }

    pub fn get_cursor_pos(&self) -> (usize, usize) {
        (self.vt.screen.cursor_row, self.vt.screen.cursor_col)
    }

    /// 获取当前可见行的wrapped状态，用于跨行链接检测
    pub fn get_visible_row_wrapped(&mut self) -> Vec<bool> {
        if self.scroll_offset == 0 {
            self.vt.screen.grid.row_wrapped.clone()
        } else {
            self.get_visible_cells().history_wraps().to_vec()
        }
    }

    pub fn get_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output_buffer)
    }

    #[inline]
    #[cfg(test)]
    fn viewport_row_to_absolute(&self, viewport_row: usize) -> usize {
        self.scrollback.len().saturating_sub(self.scroll_offset) + viewport_row
    }

    #[inline]
    fn projected_row_to_absolute(
        &self,
        projection: &ProjectedViewport,
        viewport_row: usize,
    ) -> usize {
        projection
            .view_document_row(viewport_row)
            .unwrap_or_else(|| {
                self.scrollback
                    .len()
                    .saturating_sub(projection.scroll_offset())
                    .saturating_add(
                        viewport_row.saturating_sub(usize::from(projection.canvas_head)),
                    )
            })
    }

    #[allow(dead_code)]
    pub fn select_text(&mut self, anchor: (usize, usize), active: (usize, usize)) {
        self.selection_link_text = None;
        self.inline_text_selection = None;
        self.projected_selection = None;
        self.selection = Some(Selection {
            anchor,
            active,
            mode: SelectionMode::Normal,
        });
    }

    pub fn clear_text_selection(&mut self) {
        self.word_selection_origin = None;
        self.selection_link_text = None;
        self.selection = None;
        self.projected_selection = None;
        self.inline_text_selection = None;
    }

    pub fn has_text_selection(&self) -> bool {
        self.selection.is_some()
            || self.projected_selection.is_some()
            || self.inline_text_selection.is_some()
    }

    pub(crate) fn inline_text_dragging(&self) -> bool {
        self.inline_text_selection
            .as_ref()
            .is_some_and(|selection| selection.dragging)
    }

    pub(crate) fn has_inline_text_selection(&self) -> bool {
        !self.is_alt_buffer_active()
            && self.projection_unavailable().is_none()
            && self
                .inline_text_selection
                .as_ref()
                .is_some_and(|selection| selection.range.anchor != selection.range.active)
    }

    pub(crate) fn start_inline_text_selection(
        &mut self,
        viewport: &ProjectedViewport,
        point: (usize, usize),
        mode: SelectionMode,
    ) -> bool {
        self.inline_text_scope().is_some()
            && self.start_snapshot_text_selection(viewport, point, mode)
    }

    fn start_snapshot_text_selection(
        &mut self,
        viewport: &ProjectedViewport,
        point: (usize, usize),
        mode: SelectionMode,
    ) -> bool {
        if self.projection_unavailable().is_some()
            || viewport.unavailable().is_some()
            || viewport.key().source.alternate_screen
            || !viewport.chat_rows().is_empty()
        {
            return false;
        }
        let Some(anchor) = InlineTextSelection::point(viewport, point) else {
            return false;
        };
        self.clear_text_selection();
        self.inline_text_selection = Some(InlineTextSelection {
            viewport: viewport.clone(),
            range: Selection {
                anchor,
                active: anchor,
                mode,
            },
            dragging: true,
        });
        true
    }

    pub(crate) fn update_inline_text_selection(&mut self, point: (usize, usize)) {
        let Some(selection) = self
            .inline_text_selection
            .as_mut()
            .filter(|selection| selection.dragging)
        else {
            return;
        };
        if let Some(point) = InlineTextSelection::point(&selection.viewport, point) {
            selection.range.active = point;
        }
    }

    pub(crate) fn finish_inline_text_selection(&mut self, keep: bool) {
        let Some(selection) = self
            .inline_text_selection
            .as_mut()
            .filter(|selection| selection.dragging)
        else {
            return;
        };
        if keep && selection.range.anchor != selection.range.active {
            selection.dragging = false;
        } else {
            self.clear_text_selection();
        }
    }

    fn projection_selection_revision(&self, projection: &ProjectedViewport) -> Option<u64> {
        if projection.mode() != ProjectionMode::Transformed {
            return None;
        }
        let (key, plan) = self.projection_plan_cache.as_ref()?;
        (plan.plan_revision != 0
            && projection.plan_revision == plan.plan_revision
            && self.projection_plan_key_matches_current_source(key)
            && projection.source_revision.history == key.history_revision
            && projection.source_revision.row_identity == key.row_identity_revision
            && projection.source_revision.alternate_screen == self.vt.screen.use_alt_buffer
            && plan.rows.len() == projection.document_rows()
            && plan.policy_revision == projection.policy_revision())
        .then_some(plan.plan_revision)
    }

    fn projection_plan_key_matches_current_source(&self, key: &ProjectionPlanCacheKey) -> bool {
        key.inline_scope_floor == self.inline_cli_scope_floor()
            && key
                .chat
                .as_ref()
                .is_none_or(|chat| self.chat_key_is_current(chat))
            && key.history_revision == self.history_revision
            && key.row_identity_revision == self.vt.screen.grid.identity_revision()
            && key.rows == self.vt.screen.grid.rows()
            && key.cols == self.vt.screen.grid.row_len().max(1)
            && key.row_wrapped.as_slice() == self.vt.screen.grid.row_wrapped
            && key.next_zone_id == self.next_zone_id
            && key.zone_count == self.command_zones.len()
            && key.provenance_count == self.finished_output_provenance.len()
            && key.spacing_boundaries == self.block_spacing_boundaries(key.block_spacing)
    }

    /// Carry a projected text selection across a plan rebuild instead of
    /// destroying it.
    ///
    /// A rebuild renumbers every document row, so the stored coordinates go
    /// stale — which is why this used to just clear. But the scroll position is
    /// re-anchored across this very same rebuild a few lines below, through
    /// `document_row_for_anchor`, and a selection can use the same trick: each
    /// endpoint remembers the retained raw cell it was placed on and is
    /// resolved again against the incoming plan. Without this, one line of
    /// output while any block is collapsed wiped a drag-selection.
    ///
    /// Fails closed in every ambiguous case — the selection is dropped, which
    /// is exactly the old behavior — and refuses outright in three cases where
    /// surviving would be *worse* than dying:
    ///
    /// * Block (column) mode: only the endpoints are re-anchored, while the
    ///   rows between them are re-planned. A live grid row spans the full
    ///   width but the same row in scrollback stops at its real text, so the
    ///   rectangle would silently cover different characters.
    /// * A width change, which rewraps every history group for the same reason.
    /// * A change to the effectively-hidden set, which would let rows that just
    ///   became visible fall inside a selection the user never dragged over
    ///   them.
    ///
    /// The raw (non-projected) selection stays cleared unconditionally: its
    /// copy path reads scrollback directly with no collapse awareness, so it
    /// must never be revived here.
    fn reanchor_projected_selection(&mut self, plan: &ProjectionPlan) {
        self.selection = None;
        let Some(selection) = self.projected_selection.clone() else {
            return;
        };
        if selection.mode == SelectionMode::Block
            || selection.plan_cols != plan.cols
            || selection.hidden.as_ref() != &plan.effective_collapsed
        {
            self.projected_selection = None;
            return;
        }
        let (Some(anchor), Some(active)) = (
            plan.selection_point_for_anchor(selection.anchor.anchor),
            plan.selection_point_for_anchor(selection.active.anchor),
        ) else {
            self.projected_selection = None;
            return;
        };
        self.projected_selection = Some(ProjectedSelection {
            plan_revision: plan.plan_revision,
            anchor: ProjectedSelectionEndpoint {
                point: anchor,
                ..selection.anchor
            },
            active: ProjectedSelectionEndpoint {
                point: active,
                ..selection.active
            },
            ..selection
        });
    }

    /// Assemble a projected selection with the guards a later re-anchor needs:
    /// the width the endpoints were minted at, and the identity of the
    /// effectively-hidden set they were dragged across.
    fn new_projected_selection(
        projection: &ProjectedViewport,
        plan_revision: u64,
        anchor: ProjectedSelectionEndpoint,
        active: ProjectedSelectionEndpoint,
        mode: SelectionMode,
    ) -> ProjectedSelection {
        ProjectedSelection {
            plan_revision,
            plan_cols: projection.row_view().first().map_or(0, |row| row.len()),
            hidden: std::sync::Arc::clone(&projection.effective_collapsed),
            anchor,
            active,
            mode,
        }
    }

    // Selection endpoints use the frame that received the pointer, including
    // retained rows. Never look up a replacement live row to find its wide head.
    fn snapshot_wide_head_column(cells: &[TerminalCell], column: usize) -> usize {
        column
            - usize::from(
                column > 0
                    && cells
                        .get(column)
                        .is_some_and(|cell| cell.flags.wide_continuation()),
            )
    }

    /// Mint one selection endpoint from a viewport position: its document
    /// coordinates in the current plan, plus the stable raw identity used to
    /// place it again after the plan is rebuilt.
    fn projected_selection_point(
        projection: &ProjectedViewport,
        viewport_pos: (usize, usize),
    ) -> Option<ProjectedSelectionEndpoint> {
        let mut cell = ViewportCell {
            row: viewport_pos.0,
            col: viewport_pos.1,
        };
        let cells = projection.row_view().get(cell.row)?;
        cells.get(cell.col)?;
        cell.col = Self::snapshot_wide_head_column(cells, cell.col);
        // The raw origin was already computed here and thrown away; it is
        // exactly the identity the endpoint needs to survive a rebuild.
        let anchor = match projection.view_to_raw(cell) {
            Some(origin) => ProjectedSelectionAnchor::Cell(origin),
            None => {
                let span_start = projection
                    .provenance
                    .origin_spans
                    .partition_point(|span| span.view_row < cell.row);
                if projection.provenance.origin_spans[span_start..]
                    .first()
                    .is_some_and(|span| span.view_row == cell.row)
                {
                    return None;
                }
                let row_source = projection
                    .provenance
                    .row_sources
                    .get(cell.row)
                    .copied()
                    .flatten()?;
                if !row_source.raw_row.is_tracked()
                    || !matches!(
                        projection.row_kinds().get(cell.row),
                        Some(ProjectedRowKind::Raw)
                    )
                {
                    return None;
                }
                ProjectedSelectionAnchor::Row {
                    row: row_source.raw_row,
                    col: cell.col,
                }
            }
        };
        Some(ProjectedSelectionEndpoint {
            point: (projection.view_document_row(cell.row)?, cell.col),
            anchor,
        })
    }

    fn projected_row_real_column_bounds(
        projection: &ProjectedViewport,
        row: usize,
    ) -> Option<(usize, usize)> {
        let start = projection
            .provenance
            .origin_spans
            .partition_point(|span| span.view_row < row);
        let mut spans = projection.provenance.origin_spans[start..]
            .iter()
            .take_while(|span| span.view_row == row);
        let Some(first) = spans.next() else {
            let source = projection
                .provenance
                .row_sources
                .get(row)
                .copied()
                .flatten()?;
            return (source.raw_row.is_tracked()
                && matches!(projection.row_kinds().get(row), Some(ProjectedRowKind::Raw)))
            .then(|| {
                (
                    0,
                    projection
                        .row_view()
                        .get(row)
                        .map_or(0, |cells| cells.len().saturating_sub(1)),
                )
            });
        };
        Some(spans.fold(
            (first.view_col_start, first.view_col_end.saturating_sub(1)),
            |(left, right), span| {
                (
                    left.min(span.view_col_start),
                    right.max(span.view_col_end.saturating_sub(1)),
                )
            },
        ))
    }

    /// Start a new selection at a viewport-relative position.
    /// Converts to absolute buffer coordinates internally.
    #[cfg(test)]
    pub fn start_selection(&mut self, viewport_pos: (usize, usize)) {
        self.start_selection_with_mode(viewport_pos, SelectionMode::Normal);
    }

    pub fn start_selection_in_projection(
        &mut self,
        projection: &ProjectedViewport,
        viewport_pos: (usize, usize),
        mode: SelectionMode,
    ) {
        self.word_selection_origin = None;
        self.selection_link_text = None;
        self.inline_text_selection = None;
        if !self.projection_interaction_allowed(projection) {
            self.clear_text_selection();
            return;
        }

        // An identity viewport can still stitch together retained raw rows
        // after a resize. Preserve the visible cells and their original text
        // for the whole drag, including ranges crossing that stitched row.
        if self.native_rich_enabled
            && projection.mode() == ProjectionMode::Identity
            && projection.has_native_clusters()
            && projection.provenance.origin_spans.iter().any(|span| {
                span.view_col_start != span.raw_col_start
                    || projection
                        .provenance
                        .row_sources
                        .get(span.view_row)
                        .and_then(Option::as_ref)
                        .is_some_and(|source| source.raw_row != span.raw_row)
            })
            && self.start_snapshot_text_selection(projection, viewport_pos, mode)
        {
            return;
        }

        if projection.mode() == ProjectionMode::Transformed {
            let Some(plan_revision) = self.projection_selection_revision(projection) else {
                self.clear_text_selection();
                return;
            };
            let Some(point) = Self::projected_selection_point(projection, viewport_pos) else {
                self.clear_text_selection();
                return;
            };
            self.selection = None;
            self.projected_selection = Some(Self::new_projected_selection(
                projection,
                plan_revision,
                point,
                point,
                mode,
            ));
            return;
        }
        self.projected_selection = None;
        let column = projection
            .row_view()
            .get(viewport_pos.0)
            .map_or(viewport_pos.1, |cells| {
                Self::snapshot_wide_head_column(cells, viewport_pos.1)
            });
        let abs = (
            self.projected_row_to_absolute(projection, viewport_pos.0),
            column,
        );
        self.selection = Some(Selection {
            anchor: abs,
            active: abs,
            mode,
        });
    }

    #[cfg(test)]
    fn start_selection_with_mode(&mut self, viewport_pos: (usize, usize), mode: SelectionMode) {
        let abs = (
            self.viewport_row_to_absolute(viewport_pos.0),
            viewport_pos.1,
        );
        self.selection = Some(Selection {
            anchor: abs,
            active: abs,
            mode,
        });
    }

    /// Update the active end of the current selection with a viewport-relative position.
    #[cfg(test)]
    pub fn update_selection(&mut self, viewport_pos: (usize, usize)) {
        let abs_row = self.viewport_row_to_absolute(viewport_pos.0);
        if let Some(ref mut sel) = self.selection {
            sel.active = (abs_row, viewport_pos.1);
        }
    }

    pub fn update_selection_in_projection(
        &mut self,
        projection: &ProjectedViewport,
        viewport_pos: (usize, usize),
    ) {
        self.selection_link_text = None;
        if !self.projection_interaction_allowed(projection) {
            self.clear_text_selection();
            return;
        }

        if let Some(selection) = self
            .inline_text_selection
            .as_ref()
            .filter(|selection| self.native_rich_enabled && selection.dragging)
        {
            if selection.viewport.key() == projection.key() {
                self.update_inline_text_selection(viewport_pos);
            } else {
                self.clear_text_selection();
            }
            return;
        }

        if projection.mode() == ProjectionMode::Transformed {
            let Some(plan_revision) = self.projection_selection_revision(projection) else {
                self.clear_text_selection();
                return;
            };
            let Some(point) = Self::projected_selection_point(projection, viewport_pos) else {
                return;
            };
            if !self.projected_selection_same_surface(point, point) {
                return;
            }
            let Some(selection) = self.projected_selection.as_mut() else {
                return;
            };
            if selection.plan_revision != plan_revision {
                self.clear_text_selection();
                return;
            }
            selection.active = point;
            return;
        }
        let abs_row = self.projected_row_to_absolute(projection, viewport_pos.0);
        let column = projection
            .row_view()
            .get(viewport_pos.0)
            .map_or(viewport_pos.1, |cells| {
                Self::snapshot_wide_head_column(cells, viewport_pos.1)
            });
        if let Some(ref mut sel) = self.selection {
            sel.active = (abs_row, column);
        }
    }

    /// All drag granularities share the same independent-surface boundary.
    /// Word extension may swap endpoints, so validate both old endpoints and
    /// the proposed range before any endpoint mutation.
    fn projected_selection_same_surface(
        &self,
        start: ProjectedSelectionEndpoint,
        end: ProjectedSelectionEndpoint,
    ) -> bool {
        let Some(dock) = self
            .projection_plan_cache
            .as_ref()
            .and_then(|(_, plan)| plan.chat_dock_start)
        else {
            return true;
        };
        let surface = start.point.0 < dock;
        (end.point.0 < dock) == surface
            && self.projected_selection.as_ref().is_none_or(|selection| {
                (selection.anchor.point.0 < dock) == surface
                    && (selection.active.point.0 < dock) == surface
            })
    }

    /// Select the word at the given (row, col) position in the visible grid.
    /// Word boundaries are determined by character class: alphanumeric/underscore,
    /// whitespace, or punctuation/symbols.
    #[cfg(test)]
    pub fn select_word_at(&mut self, row: usize, col: usize) {
        let Some((abs_row, left, right)) = self.word_span_at(row, col) else {
            return;
        };

        self.selection = Some(Selection {
            anchor: (abs_row, left),
            active: (abs_row, right),
            mode: SelectionMode::Normal,
        });
    }

    pub fn select_word_in_projection(
        &mut self,
        projection: &ProjectedViewport,
        row: usize,
        col: usize,
    ) {
        self.word_selection_origin = None;
        self.select_word_in_projection_inner(projection, row, col);
        self.word_selection_origin = Some((
            self.grid_version,
            self.selection,
            self.projected_selection.clone(),
        ));
    }

    fn select_word_in_projection_inner(
        &mut self,
        projection: &ProjectedViewport,
        row: usize,
        col: usize,
    ) {
        self.selection_link_text = None;
        self.inline_text_selection = None;
        if !self.projection_interaction_allowed(projection) {
            self.clear_text_selection();
            return;
        }

        let Some((start, end)) = Self::word_span_in_projection(projection, row, col) else {
            return;
        };
        if projection.mode() == ProjectionMode::Transformed {
            let Some(plan_revision) = self.projection_selection_revision(projection) else {
                self.clear_text_selection();
                return;
            };
            let Some(anchor) = Self::projected_selection_point(projection, start) else {
                self.clear_text_selection();
                return;
            };
            let Some(active) = Self::projected_selection_point(projection, end) else {
                self.clear_text_selection();
                return;
            };
            self.selection = None;
            self.projected_selection = Some(Self::new_projected_selection(
                projection,
                plan_revision,
                anchor,
                active,
                SelectionMode::Normal,
            ));
            return;
        }
        self.projected_selection = None;
        let first_row = self.projected_row_to_absolute(projection, start.0);
        let last_row = self.projected_row_to_absolute(projection, end.0);
        self.selection = Some(Selection {
            anchor: (first_row, start.1),
            active: (last_row, end.1),
            mode: SelectionMode::Normal,
        });
    }

    #[cfg(test)]
    fn word_span_at(&mut self, row: usize, col: usize) -> Option<(usize, usize, usize)> {
        let visible = self.get_visible_cells();
        if row >= visible.len() {
            return None;
        }
        let line = &visible[row];
        let (left, right) = Self::word_columns_at(line, col)?;
        let abs_row = self.viewport_row_to_absolute(row);
        Some((abs_row, left, right))
    }

    #[cfg(test)]
    fn word_columns_at(line: &[TerminalCell], col: usize) -> Option<(usize, usize)> {
        jterm_engine::selection::word_span(line, col)
    }

    fn word_span_in_projection(
        projection: &ProjectedViewport,
        row: usize,
        col: usize,
    ) -> Option<((usize, usize), (usize, usize))> {
        let rows = projection.row_view();
        let line = rows.get(row)?;
        line.get(col)?;
        let mut first = row;
        while first > 0 && projection.row_wrapped().get(first - 1) == Some(&true) {
            first -= 1;
        }
        let mut last = row;
        while last + 1 < rows.len() && projection.row_wrapped().get(last) == Some(&true) {
            last += 1;
        }
        // A single row needs no temporary cells or coordinate table.
        if first == last {
            let (left, right) = jterm_engine::selection::word_span(line, col)?;
            return Some(((row, left), (row, right)));
        }
        // Only row starts are needed to map the engine's inclusive span back
        // to the viewport. A wide glyph's synthetic wrap gap has no source.
        let mut cells = Vec::new();
        let mut offsets = Vec::with_capacity(last - first + 1);
        for (index, line) in rows.iter().enumerate().take(last + 1).skip(first) {
            let gap = index < last
                && projection.wrap_margins().get(index)
                    == Some(&jterm_engine::WrapMargin::SyntheticGap);
            let width = line.len().saturating_sub(usize::from(gap));
            if index == row && col >= width {
                return None;
            }
            offsets.push(cells.len());
            cells.extend_from_slice(&line[..width]);
        }
        let (left, right) = jterm_engine::selection::word_span(&cells, offsets[row - first] + col)?;
        let point = |column| {
            let index = offsets.partition_point(|&start| start <= column) - 1;
            (first + index, column - offsets[index])
        };
        Some((point(left), point(right)))
    }

    /// Extend an existing double-click selection using word boundaries.
    #[cfg(test)]
    pub fn extend_word_selection_to(&mut self, row: usize, col: usize) {
        let Some((target_row, target_left, target_right)) = self.word_span_at(row, col) else {
            return;
        };
        self.extend_word_selection_to_span(target_row, target_left, target_right);
    }

    pub fn extend_word_selection_in_projection(
        &mut self,
        projection: &ProjectedViewport,
        row: usize,
        col: usize,
    ) {
        self.selection_link_text = None;
        if !self.projection_interaction_allowed(projection) {
            self.clear_text_selection();
            return;
        }

        let Some((first, last)) = Self::word_span_in_projection(projection, row, col) else {
            return;
        };
        if self.word_selection_origin.is_none() {
            self.word_selection_origin = Some((
                self.grid_version,
                self.selection,
                self.projected_selection.clone(),
            ));
        }
        let Some((version, raw_origin, projected_origin)) = self.word_selection_origin.clone()
        else {
            return;
        };
        if version != self.grid_version {
            self.clear_text_selection();
            return;
        }
        self.selection = raw_origin;
        self.projected_selection = projected_origin;
        if projection.mode() == ProjectionMode::Transformed {
            let Some(plan_revision) = self.projection_selection_revision(projection) else {
                self.clear_text_selection();
                return;
            };
            let Some(target_start) = Self::projected_selection_point(projection, first) else {
                return;
            };
            let Some(target_end) = Self::projected_selection_point(projection, last) else {
                return;
            };
            if !self.projected_selection_same_surface(target_start, target_end) {
                return;
            }
            let Some(selection) = self.projected_selection.as_mut() else {
                self.projected_selection = Some(Self::new_projected_selection(
                    projection,
                    plan_revision,
                    target_start,
                    target_end,
                    SelectionMode::Normal,
                ));
                return;
            };
            if selection.plan_revision != plan_revision {
                self.clear_text_selection();
                return;
            }
            let (origin_start, origin_end) = if selection.anchor.point <= selection.active.point {
                (selection.anchor, selection.active)
            } else {
                (selection.active, selection.anchor)
            };
            if target_start.point < origin_start.point {
                selection.anchor = origin_end;
                selection.active = target_start;
            } else {
                selection.anchor = origin_start;
                selection.active = target_end;
            }
            selection.mode = SelectionMode::Normal;
            return;
        }
        let target_start = (self.projected_row_to_absolute(projection, first.0), first.1);
        let target_end = (self.projected_row_to_absolute(projection, last.0), last.1);
        let origin = self.selection.unwrap_or(Selection {
            anchor: target_start,
            active: target_end,
            mode: SelectionMode::Normal,
        });
        let left = origin.anchor.min(origin.active);
        let right = origin.anchor.max(origin.active);
        self.selection = Some(if target_start < left {
            Selection {
                anchor: right,
                active: target_start,
                mode: SelectionMode::Normal,
            }
        } else {
            Selection {
                anchor: left,
                active: target_end,
                mode: SelectionMode::Normal,
            }
        });
    }

    #[cfg(test)]
    fn extend_word_selection_to_span(
        &mut self,
        target_row: usize,
        target_left: usize,
        target_right: usize,
    ) {
        let Some(sel) = self.selection else {
            self.selection = Some(Selection {
                anchor: (target_row, target_left),
                active: (target_row, target_right),
                mode: SelectionMode::Normal,
            });
            return;
        };

        let (origin_start, origin_end) = if sel.anchor <= sel.active {
            (sel.anchor, sel.active)
        } else {
            (sel.active, sel.anchor)
        };
        let target_start = (target_row, target_left);
        let target_end = (target_row, target_right);

        self.selection = Some(if target_start < origin_start {
            Selection {
                anchor: origin_end,
                active: target_start,
                mode: SelectionMode::Normal,
            }
        } else {
            Selection {
                anchor: origin_start,
                active: target_end,
                mode: SelectionMode::Normal,
            }
        });
    }

    /// Extend an existing triple-click selection to whole viewport rows.
    #[cfg(test)]
    pub fn extend_line_selection_to(&mut self, row: usize) {
        let Some(sel) = self.selection else {
            return;
        };
        let cols = self.vt.screen.grid.row_len();
        let target_row = self.viewport_row_to_absolute(row);
        let origin_row = sel.anchor.0;

        self.selection = Some(if target_row < origin_row {
            Selection {
                anchor: (origin_row, cols.saturating_sub(1)),
                active: (target_row, 0),
                mode: SelectionMode::Normal,
            }
        } else {
            Selection {
                anchor: (origin_row, 0),
                active: (target_row, cols.saturating_sub(1)),
                mode: SelectionMode::Normal,
            }
        });
    }

    pub fn extend_line_selection_in_projection(
        &mut self,
        projection: &ProjectedViewport,
        row: usize,
    ) {
        self.selection_link_text = None;
        if !self.projection_interaction_allowed(projection) {
            self.clear_text_selection();
            return;
        }

        if projection.mode() == ProjectionMode::Transformed {
            let Some(plan_revision) = self.projection_selection_revision(projection) else {
                self.clear_text_selection();
                return;
            };
            let Some((left, right)) = Self::projected_row_real_column_bounds(projection, row)
            else {
                return;
            };
            let Some(target_start) = Self::projected_selection_point(projection, (row, left))
            else {
                return;
            };
            let Some(target_end) = Self::projected_selection_point(projection, (row, right)) else {
                return;
            };
            if !self.projected_selection_same_surface(target_start, target_end) {
                return;
            }
            let Some(selection) = self.projected_selection.as_mut() else {
                return;
            };
            if selection.plan_revision != plan_revision {
                self.clear_text_selection();
                return;
            }
            let origin_row = selection.anchor.point.0;
            let Some((origin_start, origin_end)) = self
                .projection_plan_cache
                .as_ref()
                .and_then(|(_, plan)| plan.selection_line_endpoints(origin_row))
            else {
                self.clear_text_selection();
                return;
            };
            if target_start.point.0 < origin_row {
                selection.anchor = origin_end;
                selection.active = target_start;
            } else {
                selection.anchor = origin_start;
                selection.active = target_end;
            }
            selection.mode = SelectionMode::Normal;
            return;
        }
        let Some(sel) = self.selection else {
            return;
        };
        let cols = projection.row_view().first().map_or(0, <[_]>::len);
        let target_row = self.projected_row_to_absolute(projection, row);
        let origin_row = sel.anchor.0;

        self.selection = Some(if target_row < origin_row {
            Selection {
                anchor: (origin_row, cols.saturating_sub(1)),
                active: (target_row, 0),
                mode: SelectionMode::Normal,
            }
        } else {
            Selection {
                anchor: (origin_row, 0),
                active: (target_row, cols.saturating_sub(1)),
                mode: SelectionMode::Normal,
            }
        });
    }

    pub fn select_line_in_projection(&mut self, projection: &ProjectedViewport, row: usize) {
        self.word_selection_origin = None;
        self.selection_link_text = None;
        self.inline_text_selection = None;
        if !self.projection_interaction_allowed(projection) {
            self.clear_text_selection();
            return;
        }

        if projection.mode() != ProjectionMode::Transformed {
            let cols = projection.row_view().first().map_or(0, <[_]>::len);
            self.projected_selection = None;
            let abs_row = self.projected_row_to_absolute(projection, row);
            self.selection = Some(Selection {
                anchor: (abs_row, 0),
                active: (abs_row, cols.saturating_sub(1)),
                mode: SelectionMode::Normal,
            });
            return;
        }
        let Some(plan_revision) = self.projection_selection_revision(projection) else {
            self.clear_text_selection();
            return;
        };
        let Some((left, right)) = Self::projected_row_real_column_bounds(projection, row) else {
            self.clear_text_selection();
            return;
        };
        let Some(anchor) = Self::projected_selection_point(projection, (row, left)) else {
            self.clear_text_selection();
            return;
        };
        let Some(active) = Self::projected_selection_point(projection, (row, right)) else {
            self.clear_text_selection();
            return;
        };
        self.selection = None;
        self.projected_selection = Some(Self::new_projected_selection(
            projection,
            plan_revision,
            anchor,
            active,
            SelectionMode::Normal,
        ));
    }

    #[cfg(test)]
    #[allow(dead_code)]
    fn select_extended_token_span(
        line: &[TerminalCell],
        start_col: usize,
    ) -> Option<(usize, usize)> {
        jterm_engine::selection::extended_token_span(line, start_col)
    }

    #[cfg(test)]
    fn copy_projected_selection(&self) -> Option<String> {
        self.copy_projected_selection_counted(None)
    }

    // Word bounds are computed without the physical filler before a wide
    // glyph. Copy the same logical word while preserving the configured
    // policy for ordinary drags, inline history and rectangular selections.
    fn omit_word_wrap_gap(&self) -> bool {
        self.native_wrap_growth_enabled
            || self
                .word_selection_origin
                .as_ref()
                .is_some_and(|(version, _, _)| *version == self.grid_version)
    }

    fn copy_projected_selection_counted(
        &self,
        ledger: Option<&std::cell::Cell<SelectedClipboardControls>>,
    ) -> Option<String> {
        let selection = self.projected_selection.as_ref()?;
        let (plan_key, plan) = self.projection_plan_cache.as_ref()?;
        if plan.plan_revision == 0
            || plan.plan_revision != selection.plan_revision
            || !self.projection_plan_key_matches_current_source(plan_key)
        {
            return None;
        }
        copy_projected_cells_with_clusters(
            plan,
            selection,
            &self.scrollback,
            &self.vt.screen.grid,
            self.native_rich_enabled,
            self.omit_word_wrap_gap(),
            ledger,
        )
    }

    pub(crate) fn select_link_in_projection(
        &mut self,
        viewport: &ProjectedViewport,
        link: &crate::link::Link,
        links: &[crate::link::Link],
    ) {
        self.word_selection_origin = None;
        let (start, end) = link.selection_bounds(links);
        self.start_selection_in_projection(viewport, start, SelectionMode::Normal);
        if start != end {
            self.update_selection_in_projection(viewport, end);
        }
        self.remember_link_selection(link);
    }

    /// If a normal drag covered the exact link, copy its logical destination.
    /// Any larger range or rectangular selection keeps the original layout.
    pub(crate) fn normalize_link_selection(
        &mut self,
        viewport: &ProjectedViewport,
        links: &[crate::link::Link],
    ) {
        for link in links
            .iter()
            .filter(|link| link.group == Some((link.line, link.col_start)))
        {
            let (start, end) = link.selection_bounds(links);
            if self.selection_matches_link(viewport, start, end) {
                self.remember_link_selection(link);
                break;
            }
        }
    }

    fn selection_matches_link(
        &self,
        viewport: &ProjectedViewport,
        start: (usize, usize),
        end: (usize, usize),
    ) -> bool {
        let matches = |anchor: (usize, usize), active: (usize, usize), start, end| {
            (anchor.min(active), anchor.max(active)) == (start, end)
        };
        if let Some(selection) = &self.projected_selection {
            let (Some(start), Some(end)) = (
                Self::projected_selection_point(viewport, start),
                Self::projected_selection_point(viewport, end),
            ) else {
                return false;
            };
            return selection.mode == SelectionMode::Normal
                && matches(
                    selection.anchor.point,
                    selection.active.point,
                    start.point,
                    end.point,
                );
        }
        self.selection.is_some_and(|selection| {
            selection.mode == SelectionMode::Normal
                && matches(
                    selection.anchor,
                    selection.active,
                    (self.projected_row_to_absolute(viewport, start.0), start.1),
                    (self.projected_row_to_absolute(viewport, end.0), end.1),
                )
        })
    }

    fn remember_link_selection(&mut self, link: &crate::link::Link) {
        if let Some(displayed) = self.copy_displayed_selection() {
            if displayed != link.text
                && displayed.lines().map(str::trim).collect::<String>() == link.text
            {
                self.selection_link_text = Some((displayed, link.text.clone()));
            }
        }
    }

    pub fn copy_selection(&self) -> Option<String> {
        let displayed = self.copy_displayed_selection()?;
        if let Some((original, target)) = &self.selection_link_text {
            if displayed == *original {
                return Some(target.clone());
            }
        }
        Some(displayed)
    }

    /// Only controls carried by the exact visible selected annotations are
    /// eligible. The ordinary clipboard and command guards use their own rules.
    pub(crate) fn selection_clipboard_is_unsafe(&self, text: &str) -> bool {
        let unsafe_text = crate::block_mode::clipboard_multiline_is_unsafe(text);
        #[cfg(feature = "native-grapheme-stable")]
        if let Some(state) = &self.native_rich {
            if !unsafe_text {
                return false;
            }
            let requested = SelectedClipboardControls {
                joiners: text.chars().filter(|c| *c == '\u{200d}').count(),
                presentation_selectors: text.chars().filter(|c| *c == '\u{fe0f}').count(),
                text_selectors: text.chars().filter(|c| *c == '\u{fe0e}').count(),
                wrap_keycap_selectors: 0,
            };
            if requested == SelectedClipboardControls::default()
                || requested.presentation_selectors > 0
                    && !matches!(
                        state.layout,
                        NativeGraphemeLayout::InRowGrowth
                            | NativeGraphemeLayout::ReversibleWidth
                            | NativeGraphemeLayout::ReversibleWrap
                    )
                || requested.text_selectors > 0
                    && !matches!(
                        state.layout,
                        NativeGraphemeLayout::InRowRetraction
                            | NativeGraphemeLayout::ReversibleWidth
                            | NativeGraphemeLayout::ReversibleWrap
                    )
            {
                return true;
            }
            let ledger = std::cell::Cell::new(SelectedClipboardControls::default());
            let Some(mut displayed) = self.copy_displayed_selection_counted(Some(&ledger)) else {
                return true;
            };
            let mut admitted = ledger.get();
            if state.layout == NativeGraphemeLayout::ReversibleWrap {
                admitted.presentation_selectors = admitted
                    .presentation_selectors
                    .saturating_add(admitted.wrap_keycap_selectors);
            }
            admitted.wrap_keycap_selectors = 0;
            if displayed != text || requested != admitted {
                return true;
            }
            displayed.retain(|c| !matches!(c, '\u{200d}' | '\u{fe0f}' | '\u{fe0e}'));
            return crate::block_mode::clipboard_multiline_is_unsafe(&displayed);
        }
        unsafe_text
    }

    fn copy_displayed_selection(&self) -> Option<String> {
        self.copy_displayed_selection_counted(None)
    }

    fn copy_displayed_selection_counted(
        &self,
        ledger: Option<&std::cell::Cell<SelectedClipboardControls>>,
    ) -> Option<String> {
        if self.projection_failure.is_some() {
            return None;
        }
        if let Some(selection) = &self.inline_text_selection {
            return (!self.is_alt_buffer_active())
                .then(|| selection.copy_counted(ledger, self.native_wrap_growth_enabled))
                .flatten();
        }
        if self.projected_selection.is_some() {
            return self.copy_projected_selection_counted(ledger);
        }
        if let Some(selection) = self
            .selection
            .filter(|selection| selection.mode == SelectionMode::Block)
        {
            return self.copy_wide_rectangle(selection, ledger);
        }
        self.selection.map(|sel| {
            use jterm_engine::selection::{SelectionCopy, SoftWrapSpaces};
            let scrollback_len = self.scrollback.len();
            let spaces = SoftWrapSpaces::Preserve;
            let last_selected_row = sel.anchor.max(sel.active).0;
            let mut copied = SelectionCopy::new(
                sel.anchor,
                sel.active,
                self.vt.screen.grid.row_len(),
                scrollback_len + self.vt.screen.grid.rows(),
                sel.mode == SelectionMode::Block,
                spaces,
            );
            for row in copied.rows() {
                if row < scrollback_len {
                    let line = decompress_history_row(&self.scrollback[row]);
                    let trim = self.omit_word_wrap_gap()
                        && sel.mode == SelectionMode::Normal
                        && row < last_selected_row
                        && self.scrollback[row].is_wrapped
                        && line.len().checked_sub(1).is_some_and(|gap| {
                            self.scrollback[row].synthetic_margin_gap() == Some(gap)
                        });
                    let cells = &line[..line.len().saturating_sub(usize::from(trim))];
                    copied.push_row_with_text(
                        row,
                        cells,
                        self.scrollback[row].is_wrapped,
                        |column| {
                            self.native_rich_enabled
                                .then(|| {
                                    counted_native_copy_cluster(
                                        &self.scrollback,
                                        &self.vt.screen.grid,
                                        row,
                                        column,
                                        ledger,
                                    )
                                })
                                .flatten()
                        },
                    );
                } else {
                    let grid_row = row - scrollback_len;
                    let wrapped = self.vt.screen.grid.row_wrapped[grid_row];
                    let line = &self.vt.screen.grid[grid_row];
                    let trim = self.omit_word_wrap_gap()
                        && sel.mode == SelectionMode::Normal
                        && row < last_selected_row
                        && wrapped
                        && self.vt.screen.grid.wrap_margin(grid_row) == WrapMargin::SyntheticGap;
                    let cells = &line[..line.len().saturating_sub(usize::from(trim))];
                    copied.push_row_with_text(row, cells, wrapped, |column| {
                        self.native_rich_enabled
                            .then(|| {
                                counted_native_copy_cluster(
                                    &self.scrollback,
                                    &self.vt.screen.grid,
                                    row,
                                    column,
                                    ledger,
                                )
                            })
                            .flatten()
                    });
                }
            }
            copied.finish()
        })
    }

    fn copy_wide_rectangle(
        &self,
        selection: Selection,
        ledger: Option<&std::cell::Cell<SelectedClipboardControls>>,
    ) -> Option<String> {
        use jterm_engine::selection::{SelectionCopy, SoftWrapSpaces};
        let history_len = self.scrollback.len();
        let mut copied = SelectionCopy::new(
            selection.anchor,
            selection.active,
            self.vt.screen.grid.row_len(),
            history_len + self.vt.screen.grid.rows(),
            true,
            SoftWrapSpaces::Preserve,
        );
        for row in copied.rows() {
            // Use the selected source row for both edge expansion and text.
            let history;
            let cells = if row < history_len {
                history = decompress_history_row(&self.scrollback[row]);
                history.as_slice()
            } else {
                &self.vt.screen.grid[row - history_len]
            };
            copied.push_wide_rectangle_row_with_text(row, cells, |column| {
                self.native_rich_enabled
                    .then(|| {
                        counted_native_copy_cluster(
                            &self.scrollback,
                            &self.vt.screen.grid,
                            row,
                            column,
                            ledger,
                        )
                    })
                    .flatten()
            })?;
        }
        Some(copied.finish())
    }

    pub fn scroll(&mut self, lines: isize) {
        // Native alternate-screen apps own scrolling, irrespective of whether
        // primary history or legacy synchronized snapshots are retained.
        if self.vt.screen.use_alt_buffer {
            self.scroll_offset = 0;
            return;
        }

        if lines > 0 {
            // Scroll up (show earlier lines)
            self.scroll_offset = self.scroll_offset.saturating_add(lines as usize);
        } else {
            // Scroll down (show later lines)
            self.scroll_offset = self.scroll_offset.saturating_sub((-lines) as usize);
        }

        // Clamp scroll_offset to valid range
        let max_scroll = self.scrollback.len();
        self.scroll_offset = self.scroll_offset.min(max_scroll);

        // Back at the live bottom: a purge deferred mid-read now takes effect.
        self.settle_pending_saved_line_purge();
    }

    #[cfg(test)]
    fn strip_trailing_blanks(cells: &[TerminalCell]) -> &[TerminalCell] {
        let mut end = cells.len();
        while end > 0 && cells[end - 1].is_reflow_trimmable_blank() {
            end -= 1;
        }
        &cells[..end]
    }

    #[cfg(test)]
    fn reflow_lines(
        lines: &[ScrollbackLine],
        new_cols: usize,
        blank_cell: &TerminalCell,
    ) -> Vec<ScrollbackLine> {
        let mut result = Vec::new();
        let len = lines.len();
        let mut i = 0;

        while i < len {
            let mut logical_line: Vec<TerminalCell> = Vec::new();
            let decompressed = lines[i].decompress();
            logical_line.extend_from_slice(Self::strip_trailing_blanks(&decompressed));
            while i < len && lines[i].is_wrapped {
                i += 1;
                if i < len {
                    let dc = lines[i].decompress();
                    logical_line.extend_from_slice(Self::strip_trailing_blanks(&dc));
                }
            }
            i += 1;

            if logical_line.is_empty() {
                result.push(ScrollbackLine::compress_frost_legacy(
                    &vec![*blank_cell; new_cols],
                    false,
                ));
                continue;
            }

            if new_cols == 1 {
                // A two-cell glyph cannot fit. Keep its body as a narrow cell and
                // discard the continuation placeholder so rows remain valid.
                let group_start = result.len();
                for cell in logical_line
                    .iter()
                    .filter(|cell| !cell.flags.wide_continuation())
                {
                    let mut cell = *cell;
                    cell.flags.set_wide(false);
                    result.push(ScrollbackLine::compress_frost_legacy(&[cell], true));
                }
                if result.len() > group_start {
                    if let Some(last) = result.last_mut() {
                        last.is_wrapped = false;
                    }
                }
                continue;
            }

            let mut offset = 0;
            while offset < logical_line.len() {
                let mut end = (offset + new_cols).min(logical_line.len());
                // Never split a wide body from its continuation at a row edge.
                if end < logical_line.len()
                    && logical_line[end].flags.wide_continuation()
                    && end > offset
                {
                    end -= 1;
                }
                let mut cells = logical_line[offset..end].to_vec();
                cells.resize(new_cols, *blank_cell);
                result.push(ScrollbackLine::compress_frost_legacy(
                    &cells,
                    end < logical_line.len(),
                ));
                offset = end;
            }
        }

        result
    }

    /// Normalize retained history after a burst of width changes. This is kept
    /// separate from `on_resize` so window/divider drags can debounce the O(n)
    /// decompress/reflow/recompress pass instead of freezing every pointer step.
    /// Returns `false` while a reader is scrolled back, or when a live lifecycle
    /// already entered scrollback, and the caller must retry later. Returns
    /// `true` when the current resize needs no further normalization work.
    pub fn normalize_scrollback_width(&mut self) -> bool {
        if self.scrollback.is_empty() {
            return true;
        }
        // Completed no-op even while a reader/execution owns old-width rows.
        // A later real resize schedules normalization at its new width.
        if self.native_rich_enabled && self.vt.screen.grid.row_len() == 1 {
            return true;
        }
        // Reflow changes the number of physical rows, so doing it underneath a
        // reader invalidates the viewport's distance-from-bottom anchor. Keep
        // the old-width rows (the viewport materializer pads/crops them safely)
        // until the user returns to the live bottom, then normalize once.
        if self.scroll_offset > 0 || self.inline_cli_owner_active() {
            // Keep dense source coordinates stable for this live execution.
            // The retained projection still performs width-aware lazy reflow.
            return false;
        }
        let old_scrollback_len = self.scrollback.len();
        let live_start = match self.current_zone_state {
            ZoneState::PromptStarted(prompt_start)
            | ZoneState::CommandStarted(prompt_start, _)
            | ZoneState::OutputStarted(prompt_start, _, _) => Some(prompt_start),
            ZoneState::Idle => None,
        };
        // Once a long-running block's prompt has entered scrollback, changing
        // physical wrapping would require mapping anchors inside a logical
        // line. Defer that optional history cleanup instead of severing the
        // running lifecycle (and Agent execution correlation) mid-command.
        if live_start.is_some_and(|start| start < old_scrollback_len) {
            self.clear_text_selection();
            return false;
        }
        let cols = self.vt.screen.grid.row_len().max(1);
        // Historical padding must stay neutral even when a live application has
        // a non-default background active at the instant the resize settles.
        if self.native_rich_enabled {
            if !self.scrollback.reflow_frost_native(
                cols,
                TerminalCell::default(),
                self.max_scrollback,
            ) {
                // The retained source is still intact and available through
                // lazy projection. Retrying the same unsupported source at
                // the same width would only repeat its preflight scan.
                return true;
            }
        } else {
            self.scrollback = std::mem::take(&mut self.scrollback).reflow_frost_legacy(
                cols,
                TerminalCell::default(),
                self.max_scrollback,
            );
        }
        self.bump_history_revision();
        let new_scrollback_len = self.scrollback.len();
        self.kitty_graphics
            .on_scrollback_reflow(old_scrollback_len, new_scrollback_len);
        let translate_grid_row =
            |row: usize| new_scrollback_len.saturating_add(row.saturating_sub(old_scrollback_len));
        self.scroll_offset = 0;
        // Selection endpoints cannot be mapped through arbitrary reflow. Block
        // metadata can: zones whose prompt was in reflowed history lose only
        // their row anchors while keeping identity/metadata/output snapshots;
        // zones and a live lifecycle still in the unchanged grid shift by the
        // new scrollback prefix length.
        self.clear_text_selection();
        // Reflow evicts on a different boundary than a row trim, so this loop
        // owns its own flag rather than sharing one with the trim path.
        let mut evicted_any = false;
        for zone in &mut self.command_zones {
            if zone.rows_evicted {
                continue;
            }
            if zone.prompt_start < old_scrollback_len {
                zone.rows_evicted = true;
                evicted_any = true;
                zone.prompt_start = 0;
                zone.command_start = None;
                zone.output_start = None;
                zone.output_start_col = 0;
                zone.output_end = None;
            } else {
                zone.prompt_start = translate_grid_row(zone.prompt_start);
                for row in [
                    zone.command_start.as_mut(),
                    zone.output_start.as_mut(),
                    zone.output_end.as_mut(),
                ]
                .into_iter()
                .flatten()
                {
                    *row = translate_grid_row(*row);
                }
            }
        }
        if evicted_any {
            self.drop_orphaned_output_provenance();
        }
        self.current_zone_state = match std::mem::take(&mut self.current_zone_state) {
            ZoneState::Idle => ZoneState::Idle,
            ZoneState::PromptStarted(prompt_start) => {
                ZoneState::PromptStarted(translate_grid_row(prompt_start))
            }
            ZoneState::CommandStarted(prompt_start, command_start) => ZoneState::CommandStarted(
                translate_grid_row(prompt_start),
                translate_grid_row(command_start),
            ),
            ZoneState::OutputStarted(prompt_start, command_start, output_start) => {
                ZoneState::OutputStarted(
                    translate_grid_row(prompt_start),
                    translate_grid_row(command_start),
                    translate_grid_row(output_start),
                )
            }
        };
        self.current_command_extent_row = self.current_command_extent_row.map(translate_grid_row);
        self.current_output_extent_row = self.current_output_extent_row.map(translate_grid_row);
        if let Some(pending) = self.idle_background_output.as_mut() {
            pending.start_row = translate_grid_row(pending.start_row);
            pending.last_row = translate_grid_row(pending.last_row);
        }
        self.grid_version = self.grid_version.wrapping_add(1);
        self.visible_cells_cache = None;
        true
    }

    pub fn on_resize(&mut self, cols: usize, rows: usize) {
        native_retraction::bump(self);
        if cols == 0 || rows == 0 {
            return;
        }

        let (cols, rows) = clamp_terminal_dimensions(cols, rows);
        if cols != self.vt.screen.grid.row_len() {
            if let Some(pending) = self.idle_background_output.as_mut() {
                // The retained byte stream does not encode reflow. Do not
                // present a mixed-width reconstruction as an exact snapshot.
                if pending.anchor_started {
                    pending.raw_truncated = true;
                } else {
                    pending.columns = cols;
                }
            }
        }
        if cols != self.vt.screen.grid.row_len() {
            let primary = if self.vt.screen.use_alt_buffer {
                &self.vt.screen.alt_grid
            } else {
                &self.vt.screen.grid
            };
            let row_ids = primary.row_ids().to_vec();
            for row_id in row_ids {
                self.invalidate_finished_output_span(row_id, 0, usize::MAX);
            }
        }
        if rows != self.vt.screen.grid.rows() || cols != self.vt.screen.grid.row_len() {
            self.retire_native_wheel();
        }
        let geometry = self
            .vt
            .screen
            .resize_frost_legacy_with_alternate_cursor_gravity(rows, cols)
            .geometry;
        if geometry.old_rows != rows {
            let alternate = if self.vt.screen.use_alt_buffer {
                &self.vt.screen.grid
            } else {
                &self.vt.screen.alt_grid
            };
            self.kitty_graphics
                .retain_alternate_anchors(alternate.row_ids());
        }
        for line in geometry.transferred {
            self.push_scrollback_compressed(line);
        }
        if !self.vt.screen.use_alt_buffer && geometry.old_rows > rows {
            // A resize can evict retained rows. Rebase command-zone anchors
            // before returning them to the caller.
            self.settle_zone_row_trim();
        }

        // CRITICAL: Sync row_versions size with grid size to prevent dirty mark loss
        // When grid grows, we need to extend row_versions; when it shrinks, truncate it
        if rows != self.row_versions.len() {
            self.row_versions.resize(rows, self.grid_version);
        }

        // Resizing the live grid must not cancel a user's scrollback read. A
        // row shrink may have pushed grid rows into history above, and the
        // push helper already increased the offset to keep the same top row.
        // Growing or changing width leaves the retained-history distance valid.
        self.scroll_offset = self.scroll_offset.min(self.scrollback.len());
        // Width resize mutates grid rows, but retained scrollback keeps its old
        // width until the deferred normalization pass. Clamp a C-row column
        // only while that row is still in the resized (possibly hidden
        // primary) grid.
        if matches!(
            self.current_zone_state,
            ZoneState::OutputStarted(_, _, output_start)
                if output_start >= self.scrollback.len()
        ) {
            self.current_output_start_col = self
                .current_output_start_col
                .map(|col| col.min(cols.saturating_sub(1)));
        }
        let last_buffer_row = self.scrollback.len().saturating_add(rows).saturating_sub(1);
        self.current_output_extent_row = self
            .current_output_extent_row
            .map(|row| row.min(last_buffer_row));
        // Resizing mutates every structural assumption behind the visible-cell
        // cache. Bump the version and invalidate explicitly; otherwise a cached
        // pre-resize Arc can be returned with stale row/column dimensions.
        self.grid_version = self.grid_version.wrapping_add(1);
        self.row_versions.fill(self.grid_version);
        self.visible_cells_cache = None;
    }

    pub fn get_dimensions(&self) -> (usize, usize) {
        if self.vt.screen.grid.is_empty() {
            (0, 0)
        } else {
            (self.vt.screen.grid.row_len(), self.vt.screen.grid.rows())
        }
    }

    #[inline]
    #[cfg(test)]
    pub fn row_selection_cols(&self, viewport_row: usize) -> Option<(usize, usize)> {
        let abs_row = self.viewport_row_to_absolute(viewport_row);
        self.selection_cols_at_absolute_row(abs_row)
    }

    #[inline]
    pub fn row_selection_cols_in_projection(
        &self,
        projection: &ProjectedViewport,
        viewport_row: usize,
    ) -> Option<(usize, usize)> {
        if let Some(selection) = &self.inline_text_selection {
            return (projection.unavailable().is_none()
                && projection.view_revision() == selection.viewport.view_revision()
                && projection.has_canvas_head() == selection.viewport.has_canvas_head())
            .then(|| selection.columns(viewport_row))
            .flatten();
        }
        if !self.projection_interaction_allowed(projection) {
            return None;
        }

        if projection.mode() == ProjectionMode::Transformed {
            let selection = self.projected_selection.as_ref()?;
            let (plan_key, plan) = self.projection_plan_cache.as_ref()?;
            if plan.plan_revision == 0
                || plan.plan_revision != selection.plan_revision
                || projection.plan_revision != selection.plan_revision
                || !self.projection_plan_key_matches_current_source(plan_key)
                || !matches!(
                    projection.row_kinds().get(viewport_row),
                    Some(ProjectedRowKind::Raw)
                )
            {
                return None;
            }
            let document_row = projection.view_document_row(viewport_row)?;
            let (start, end) = if selection.anchor.point <= selection.active.point {
                (selection.anchor.point, selection.active.point)
            } else {
                (selection.active.point, selection.anchor.point)
            };
            if document_row < start.0 || document_row > end.0 {
                return None;
            }
            let (mut left, mut right) = if selection.mode == SelectionMode::Block {
                (
                    selection.anchor.point.1.min(selection.active.point.1),
                    selection.anchor.point.1.max(selection.active.point.1),
                )
            } else {
                (
                    if document_row == start.0 { start.1 } else { 0 },
                    if document_row == end.0 {
                        end.1
                    } else {
                        usize::MAX
                    },
                )
            };
            let (real_left, real_right) =
                Self::projected_row_real_column_bounds(projection, viewport_row)?;
            left = left.max(real_left);
            right = right.min(real_right);
            if selection.mode == SelectionMode::Block {
                let cells = projection.row_view().get(viewport_row)?;
                return wide_atomic_selection_columns(left, right, |column| {
                    (real_left..=real_right)
                        .contains(&column)
                        .then(|| cells.get(column).map(|cell| cell.flags))
                        .flatten()
                });
            }
            if projection
                .row_view()
                .get(viewport_row)
                .and_then(|cells| cells.get(right))
                .is_some_and(|cell| cell.flags.wide())
            {
                right = right.saturating_add(1).min(real_right);
            }
            return (left <= right).then_some((left, right));
        }
        let abs_row = self.projected_row_to_absolute(projection, viewport_row);
        let (left, right) = self.selection_cols_at_absolute_row(abs_row)?;
        if self
            .selection
            .is_some_and(|selection| selection.mode == SelectionMode::Block)
        {
            let cells = projection.row_view().get(viewport_row)?;
            return wide_atomic_selection_columns(
                left,
                right.min(cells.len().checked_sub(1)?),
                |column| cells.get(column).map(|cell| cell.flags),
            );
        }
        Some((left, right))
    }

    fn selection_cols_at_absolute_row(&self, abs_row: usize) -> Option<(usize, usize)> {
        let sel = self.selection?;
        let (start, end) = if sel.anchor <= sel.active {
            (sel.anchor, sel.active)
        } else {
            (sel.active, sel.anchor)
        };

        if abs_row < start.0 || abs_row > end.0 {
            return None;
        }

        match sel.mode {
            SelectionMode::Block => {
                let col_min = sel.anchor.1.min(sel.active.1);
                let col_max = sel.anchor.1.max(sel.active.1);
                Some((col_min, col_max))
            }
            SelectionMode::Normal => {
                let col_start = if abs_row == start.0 { start.1 } else { 0 };
                let col_end = if abs_row == end.0 { end.1 } else { usize::MAX };
                Some((col_start, col_end))
            }
        }
    }

    // IME support methods
    pub fn set_preedit(&mut self, text: String, selection: Option<std::ops::Range<usize>>) {
        self.preedit_text = text;
        self.preedit_selection = selection;
    }

    pub fn clear_preedit(&mut self) {
        self.preedit_text.clear();
        self.preedit_selection = None;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn color_spec_utf8_is_rejected_without_changing_ascii_semantics() {
        for invalid in [
            "#aéabc",
            "#abcéa",
            "#界abc",
            "#a界ab",
            "rgb:é/00/00",
            "#zz0000",
            "unknown",
        ] {
            assert_eq!(
                jterm_engine::colors::DynamicColorState::parse_frost_color_spec(invalid),
                None,
                "{invalid}"
            );
        }
        for (spec, expected) in [
            ("#a1B2c3", (161, 178, 195)),
            ("#+1+2+3", (1, 2, 3)),
            ("rgb:+1/ff/100", (1, 255, 0)),
            ("rgb:ffff/8080/0000", (255, 128, 0)),
            ("rgb:1/ff/100", (1, 255, 0)),
            ("rgb:0100/ffff/0100", (0, 255, 0)),
        ] {
            assert_eq!(
                jterm_engine::colors::DynamicColorState::parse_frost_color_spec(spec),
                Some(expected)
            );
        }
    }

    #[test]
    fn color_spec_utf8_production_osc_preserves_state_and_emits_no_reply() {
        for terminator in ["\x07", "\x1b\\"] {
            for command in ["4;7", "10", "11", "12", "999"] {
                for invalid in [
                    "#aéabc",
                    "#abcéa",
                    "#界abc",
                    "#a界ab",
                    "rgb:é/00/00",
                    "#zz0000",
                    "unknown",
                ] {
                    let input = format!("\x1b]{command};{invalid}{terminator}");
                    // Every byte split includes interior UTF-8 and ESC/ST boundaries.
                    for split in 0..=input.len() {
                        let mut terminal = super::TerminalState::new(10, 3);
                        terminal.process_input(b"\x1b]4;7;#112233\x07\x1b]10;#445566\x07\x1b]11;#778899\x07\x1b]12;#aabbcc\x07");
                        let before = (
                            terminal.colors.dynamic_palette,
                            terminal.colors.dynamic_fg,
                            terminal.colors.dynamic_bg,
                            terminal.colors.dynamic_cursor_color,
                        );
                        assert!(terminal.output_buffer.is_empty());
                        terminal.process_input(&input.as_bytes()[..split]);
                        terminal.process_input(&input.as_bytes()[split..]);
                        assert_eq!(
                            (
                                terminal.colors.dynamic_palette,
                                terminal.colors.dynamic_fg,
                                terminal.colors.dynamic_bg,
                                terminal.colors.dynamic_cursor_color
                            ),
                            before,
                            "{command} {invalid} split {split}"
                        );
                        assert!(
                            terminal.output_buffer.is_empty(),
                            "invalid color emitted reply"
                        );
                        terminal.process_input(b"\x1b]10;#123456\x07\x1b]10;?\x1b\\");
                        assert_eq!(terminal.colors.dynamic_fg, Some((0x12, 0x34, 0x56)));
                        assert_eq!(terminal.output_buffer, b"\x1b]10;rgb:1212/3434/5656\x1b\\");
                    }
                }
            }
        }
    }

    #[test]
    fn osc_133_requires_an_exact_marker_field() {
        let mut terminal = super::TerminalState::new(40, 8);

        terminal.process_input(b"\x1b]133;Attack\x07");
        assert_eq!(terminal.live_prompt_row(), None);

        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;Bogus\x07");
        assert_eq!(
            terminal.agent_prompt_status(),
            super::AgentPromptStatus::ShellIntegrationUnavailable
        );

        terminal.process_input(b"\x1b]133;B\x07echo ok\r\n");
        terminal.process_input(b"\x1b]133;Command\x07");
        assert!(!terminal.is_command_running());

        terminal.process_input(b"\x1b]133;C;id=run-1\x07ok");
        terminal.process_input(b"\x1b]133;Danger;0;id=run-1\x07");
        assert!(terminal.is_command_running());
        assert!(terminal.command_zones.is_empty());
    }

    #[test]
    fn ordinary_osc_133_lifecycle_rejects_a_mismatched_d_id_without_consuming_state() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07echo ok\r\n\x1b]133;C;id=run-1\x07ok\r\n",
        );

        terminal.process_input(b"\x1b]133;D;0;id=spoof\x07");
        assert!(terminal.is_command_running());
        assert!(terminal.command_zones.is_empty());
        assert!(terminal.take_completed_commands().is_empty());

        terminal.process_input(b"\x1b]133;D;0;id=run-1\x07");
        assert!(!terminal.is_command_running());
        assert_eq!(terminal.command_zones.len(), 1);
        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].id.as_deref(), Some("run-1"));
    }

    #[test]
    fn explicit_invalid_d_ids_never_fall_back_to_the_live_command() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(
            b"\x1b]133;A;id=run-1\x07$ \x1b]133;B;id=run-1\x07echo ok\r\n\x1b]133;C;id=run-1\x07ok\r\n",
        );

        for invalid in ["", "bad%ZZ"] {
            terminal.process_input(format!("\x1b]133;D;0;id={invalid}\x07").as_bytes());
            assert!(terminal.is_command_running(), "accepted {invalid:?}");
            assert!(terminal.command_zones.is_empty());
            assert!(terminal.take_completed_commands().is_empty());
        }
        // Genuinely past the wire cap, so it never decodes to an id at all.
        // 193 used to belong on this list, back when the wire field was bounded
        // by the journal's grammar; it is a perfectly good correlation token
        // that simply does not match, which the test below covers.
        let oversized = "x".repeat(jterm_core::parser::MAX_OSC133_ID_BYTES + 1);
        terminal.process_input(format!("\x1b]133;D;0;id={oversized}\x07").as_bytes());
        assert!(terminal.is_command_running());
        assert!(terminal.command_zones.is_empty());
        assert!(terminal.take_completed_commands().is_empty());

        terminal.process_input(b"\x1b]133;D;0;id=run-1\x07");
        assert_eq!(terminal.take_completed_commands().len(), 1);
    }

    /// A shift that moves one half of a double-width character without the
    /// other leaves an orphaned glyph beside a stale spacer, and every column
    /// after it on that row is one out. This is the path a line editor takes
    /// when you type into the middle of an existing line, so it fires on
    /// ordinary interactive use of any CJK prompt.
    #[test]
    fn ich_does_not_split_a_double_width_pair() {
        let mut terminal = super::TerminalState::new(10, 2);
        terminal.process_input("ab中cd".as_bytes());

        // Insert with the cursor on the continuation half of 中.
        terminal.process_input(b"\x1b[1;4H\x1b[2@");

        for col in 0..terminal.vt.screen.grid.row_len() {
            let cell = terminal.vt.screen.grid.get(0, col);
            if cell.flags.wide() {
                assert!(
                    col + 1 < terminal.vt.screen.grid.row_len()
                        && terminal
                            .vt
                            .screen
                            .grid
                            .get(0, col + 1)
                            .flags
                            .wide_continuation(),
                    "lead at {col} lost its continuation"
                );
            }
            if cell.flags.wide_continuation() {
                assert!(
                    col > 0 && terminal.vt.screen.grid.get(0, col - 1).flags.wide(),
                    "continuation at {col} lost its lead"
                );
            }
        }
    }

    #[test]
    fn dch_takes_both_halves_of_a_pair_it_cuts() {
        let mut terminal = super::TerminalState::new(10, 2);
        terminal.process_input("ab中cd".as_bytes());

        // Delete a window whose right edge falls inside 中.
        terminal.process_input(b"\x1b[1;2H\x1b[2P");

        for col in 0..terminal.vt.screen.grid.row_len() {
            let cell = terminal.vt.screen.grid.get(0, col);
            if cell.flags.wide() {
                assert!(
                    col + 1 < terminal.vt.screen.grid.row_len()
                        && terminal
                            .vt
                            .screen
                            .grid
                            .get(0, col + 1)
                            .flags
                            .wide_continuation(),
                    "lead at {col} lost its continuation"
                );
            }
            if cell.flags.wide_continuation() {
                assert!(
                    col > 0 && terminal.vt.screen.grid.get(0, col - 1).flags.wide(),
                    "continuation at {col} lost its lead"
                );
            }
        }
    }

    /// `parser` keeps two caps apart on purpose: `id=` is an opaque correlation
    /// token on the wire, which a producer other than jsh may make longer, and
    /// jsh's narrower journal grammar applies only where a record is persisted.
    /// Bounding the wire field with the journal's cap made frost reject ids of
    /// 193..=1024 bytes that core, anvil, forge and ember all accept — and a
    /// `D` carrying one reads as forged, so the zone finalizes stale with no
    /// exit code.
    #[test]
    fn an_osc_133_id_longer_than_the_journal_grammar_still_completes_its_block() {
        let long_id = "x".repeat(300);
        assert!(long_id.len() > jterm_core::execution_journal::MAX_EXECUTION_ID_BYTES);
        assert!(long_id.len() <= jterm_core::parser::MAX_OSC133_ID_BYTES);

        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(
            format!("\x1b]133;A\x07$ \x1b]133;B\x07echo ok\r\n\x1b]133;C;id={long_id}\x07ok\r\n")
                .as_bytes(),
        );
        terminal.process_input(format!("\x1b]133;D;0;id={long_id}\x07").as_bytes());

        assert!(!terminal.is_command_running());
        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].id.as_deref(), Some(long_id.as_str()));
    }

    /// The narrowing still happens, just at the boundary that owns it: an id
    /// too long for jsh's grammar must not enter the journal envelope.
    #[test]
    fn a_long_wire_id_is_still_refused_by_the_journal_grammar() {
        let long_id = "x".repeat(300);
        assert!(!jterm_core::execution_journal::is_valid_jsh_execution_id(
            &long_id
        ));
    }

    #[test]
    fn ordinary_d_id_falls_back_to_a_b_identity_when_c_omits_it() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A;id=run-7\x07$ \x1b]133;B;id=run-7\x07");
        terminal.process_input(b"echo ok\r\n\x1b]133;C;cmdline_url=echo%20ok\x07ok\r\n");

        terminal.process_input(b"\x1b]133;D;0;id=other\x07");
        assert!(terminal.is_command_running());
        assert!(terminal.take_completed_commands().is_empty());

        terminal.process_input(b"\x1b]133;D;0;id=run-7\x07");
        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].id.as_deref(), Some("run-7"));
        assert_eq!(completed[0].agent_generation, None);
    }

    #[test]
    fn agent_with_anonymous_c_rejects_even_the_a_b_id_until_anonymous_d() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A;id=run-8\x07$ \x1b]133;B;id=run-8\x07");
        terminal
            .arm_agent_execution(8, "echo ok")
            .expect("fresh prompt is ready");
        terminal.process_input(b"echo ok\r\n\x1b]133;C;cmdline_url=echo%20ok\x07ok\r\n");

        terminal.process_input(b"\x1b]133;D;0;id=run-8\x07");
        assert!(terminal.is_command_running());
        assert!(terminal.take_completed_commands().is_empty());

        terminal.process_input(b"\x1b]133;D;0\x07");
        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].id.as_deref(), Some("run-8"));
        assert_eq!(completed[0].agent_generation, Some(8));
    }

    #[test]
    fn consumed_d_id_cannot_be_adopted_by_a_later_anonymous_command() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(
            b"\x1b]133;A;id=run-1\x07$ \x1b]133;B;id=run-1\x07one\r\n\x1b]133;C;id=run-1\x07one\x1b]133;D;0;id=run-1\x07",
        );
        assert_eq!(terminal.take_completed_commands().len(), 1);

        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07two\r\n\x1b]133;C\x07two");
        terminal.process_input(b"\x1b]133;D;0;id=run-1\x07");
        assert!(terminal.is_command_running());
        assert!(terminal.take_completed_commands().is_empty());

        terminal.process_input(b"\x1b]133;D;0\x07");
        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].command, "two");
        assert_eq!(completed[0].id, None);
    }

    #[test]
    fn consumed_execution_id_authority_is_bounded_to_the_recent_window() {
        let mut terminal = super::TerminalState::new(8, 2);
        for index in 0..=super::MAX_CONSUMED_EXECUTION_IDS {
            terminal.remember_consumed_execution_id(Some(&format!("run-{index}")));
        }
        assert_eq!(
            terminal.consumed_execution_ids.len(),
            super::MAX_CONSUMED_EXECUTION_IDS
        );
        assert!(!terminal.execution_id_was_consumed("run-0"));
        assert!(terminal
            .execution_id_was_consumed(&format!("run-{}", super::MAX_CONSUMED_EXECUTION_IDS)));
    }

    #[test]
    fn anonymous_active_agent_rejects_a_late_named_d_and_keeps_its_generation() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(
            b"\x1b]133;A;id=run-1\x07$ \x1b]133;B;id=run-1\x07one\r\n\x1b]133;C;id=run-1\x07one\x1b]133;D;0;id=run-1\x07",
        );
        terminal.take_completed_commands();

        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        terminal
            .arm_agent_execution(8, "echo safe")
            .expect("anonymous prompt is ready");
        terminal.process_input(b"echo safe\r\n\x1b]133;C;cmdline_url=echo%20safe\x07safe");

        terminal.process_input(b"\x1b]133;D;0;id=run-1\x07");
        assert!(terminal.is_command_running());
        assert!(terminal.take_completed_commands().is_empty());

        terminal.process_input(b"\x1b]133;D;0\x07");
        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].command, "echo safe");
        assert_eq!(completed[0].id, None);
        assert_eq!(completed[0].agent_generation, Some(8));
    }

    #[test]
    fn osc_133_visible_command_capture_is_bounded_without_becoming_background() {
        fn run(command: &str) -> super::TerminalState {
            let mut terminal = super::TerminalState::new(40, 8);
            terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
            terminal.process_input(command.as_bytes());
            terminal.process_input(b"\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07");
            terminal
        }

        // Reaching the cap exactly is still a complete capture.
        let exact = "x".repeat(super::MAX_CAPTURED_COMMAND_BYTES);
        let mut terminal = run(&exact);
        let zone = terminal.command_zones.back().expect("exact command zone");
        assert_eq!(zone.command.as_deref(), Some(exact.as_str()));
        assert!(!zone.command_truncated);
        assert_eq!(terminal.take_completed_commands().len(), 1);

        // One byte beyond it retains an exact safe prefix and explicitly
        // remains a command lifecycle. The incomplete prefix is not emitted
        // to executable-looking CompletedCommand consumers.
        let oversized = format!("echo {}", "x".repeat(super::MAX_CAPTURED_COMMAND_BYTES));
        let mut terminal = run(&oversized);
        let zone = terminal
            .command_zones
            .back()
            .expect("oversized command zone");
        let command = zone.command.as_deref().expect("bounded command identity");
        assert_eq!(command.len(), super::MAX_CAPTURED_COMMAND_BYTES);
        assert_eq!(command, &oversized[..super::MAX_CAPTURED_COMMAND_BYTES]);
        assert!(zone.command_truncated);
        assert!(!matches!(
            crate::block_mode::classify(zone.command.as_deref(), zone.exit_code),
            crate::block_mode::BlockOutcome::Background
        ));
        assert!(terminal.take_completed_commands().is_empty());
    }

    #[test]
    fn osc_133_long_command_metadata_keeps_a_utf8_safe_prefix() {
        let prefix = "x".repeat(super::MAX_CAPTURED_COMMAND_BYTES - 1);
        // The first byte of the encoded emoji reaches the byte cap. Capture
        // must back up to the preceding UTF-8 boundary, not reject the whole
        // command and silently classify the C lifecycle as Background.
        let c_mark = format!("\x1b]133;C;cmdline_url={prefix}%F0%9F%98%80\x07");
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        terminal.process_input(c_mark.as_bytes());
        terminal.process_input(b"out\r\n\x1b]133;D;0\x07");

        let zone = terminal
            .command_zones
            .back()
            .expect("metadata command zone");
        assert_eq!(zone.command.as_deref(), Some(prefix.as_str()));
        assert!(zone.command_truncated);
        assert!(!matches!(
            crate::block_mode::classify(zone.command.as_deref(), zone.exit_code),
            crate::block_mode::BlockOutcome::Background
        ));
        assert!(terminal.take_completed_commands().is_empty());
    }

    #[test]
    fn exhausted_block_ids_seal_history_instead_of_reusing_an_identity() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.next_zone_id = u64::MAX;
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07true\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07",
        );

        assert!(terminal.command_zones.is_empty());
        assert_eq!(terminal.next_zone_id, u64::MAX);
        // Non-UI consumers still receive the bounded completion observation.
        assert_eq!(terminal.take_completed_commands().len(), 1);
    }

    #[test]
    fn osc_133_captures_output_without_a_trailing_newline_at_d_or_next_a() {
        let mut completed = super::TerminalState::new(40, 8);
        completed.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07printf foo\r\n\x1b]133;C\x07foo\x1b]133;D;0\x07",
        );
        let zone = completed.command_zones.back().expect("completed block");
        assert_eq!(completed.zone_output_text(zone.id).as_deref(), Some("foo"));
        assert_eq!(completed.take_completed_commands()[0].output, "foo");

        let mut stale = super::TerminalState::new(40, 8);
        stale.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07printf foo\r\n\x1b]133;C\x07foo\x1b]133;A\x07",
        );
        let zone = stale.command_zones.back().expect("stale block");
        assert_eq!(
            zone.completion_provenance,
            crate::block_mode::CompletionProvenance::BoundaryInferred
        );
        assert_eq!(stale.zone_output_text(zone.id).as_deref(), Some("foo"));
    }

    #[test]
    fn osc_133_first_row_output_tracks_leftward_cr_bs_and_cup_writes() {
        let cases: [(&[u8], &str); 3] = [
            (b"\rRESULT", "RESULT"),
            (b"\x08Z", "Z"),
            (b"\x1b[1;1HRESULT", "RESULT"),
        ];
        for (motion_and_output, expected) in cases {
            let mut terminal = super::TerminalState::new(40, 8);
            terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07");
            terminal.process_input(motion_and_output);
            terminal.process_input(b"\x1b]133;D;0\x07");

            let id = terminal.command_zones.back().expect("completed block").id;
            assert_eq!(terminal.zone_output_text(id).as_deref(), Some(expected));
            assert_eq!(terminal.take_completed_commands()[0].output, expected);
        }

        let mut stale = super::TerminalState::new(40, 8);
        stale.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07\rRESULT\x1b]133;A\x07",
        );
        let id = stale.command_zones.back().expect("stale block").id;
        assert_eq!(stale.zone_output_text(id).as_deref(), Some("RESULT"));
    }

    #[test]
    fn active_app_extent_does_not_shrink_when_output_moves_cursor_up() {
        let mut terminal = super::TerminalState::new(40, 8);
        assert!(!terminal.has_usable_block_partitions());
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07");
        terminal.process_input(b"\r\none\r\ntwo");
        let painted_extent = terminal.active_app_extent_row().expect("running extent");
        assert!(painted_extent >= 2);

        // Move above already painted output without writing there. Mouse
        // ownership must keep the lower output row in the active surface.
        terminal.process_input(b"\x1b[1;1H");
        let cursor = terminal.scrollback_len() + terminal.get_cursor_pos().0;
        assert!(cursor < painted_extent);
        assert_eq!(terminal.active_app_extent_row(), Some(painted_extent));
        assert!(terminal.has_usable_block_partitions());
    }

    #[test]
    fn osc_133_alt_screen_paint_never_extends_primary_output() {
        let mut terminal = super::TerminalState::new(20, 8);
        // A sentinel below the primary cursor makes an alt-derived end row
        // observable as leaked command output, not merely excess blank rows.
        terminal.process_input(b"\x1b[8;1HSECRET\x1b[1;1H");
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07vim\r\n\x1b]133;C\x07");
        let output_start = match terminal.current_zone_state {
            super::ZoneState::OutputStarted(_, _, output_start) => output_start,
            _ => panic!("running command"),
        };

        terminal.process_input(b"\x1b[?1049h\x1b[8;1HALT PAINT\x1b[?1049l");
        terminal.process_input(b"\x1b]133;D;0\x07");

        let zone = terminal.command_zones.back().expect("completed block");
        assert_eq!(zone.output_end, Some(output_start));
        assert_eq!(terminal.zone_output_text(zone.id), None);
        assert_eq!(terminal.take_completed_commands()[0].output, "");
    }

    #[test]
    fn resize_keeps_live_output_coordinates_inside_the_resized_buffer() {
        let mut narrow = super::TerminalState::new(12, 4);
        narrow.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x0712345678\x1b]133;C\x07");
        narrow.on_resize(5, 4);
        assert_eq!(narrow.current_output_start_col, Some(4));
        narrow.process_input(b"Z\x1b]133;D;0\x07");
        let id = narrow.command_zones.back().expect("completed block").id;
        assert_eq!(narrow.zone_output_text(id).as_deref(), Some("Z"));

        // Once the C row is in scrollback it still has the old width; only
        // grid-local columns follow an immediate width resize.
        let mut history = super::TerminalState::new(20, 2);
        history.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x0712345678\x1b]133;C\x07Z\r\none\r\n");
        let output_start = match history.current_zone_state {
            super::ZoneState::OutputStarted(_, _, output_start) => output_start,
            _ => panic!("running command"),
        };
        assert!(output_start < history.scrollback.len());
        history.on_resize(5, 2);
        assert_eq!(history.current_output_start_col, Some(10));
        history.process_input(b"\x1b]133;D;0\x07");
        let id = history.command_zones.back().expect("completed block").id;
        assert_eq!(history.zone_output_text(id).as_deref(), Some("Z\none"));

        let mut truncated = super::TerminalState::new(10, 4);
        truncated.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07\x1b[4;1HOLDTAIL");
        truncated.process_input(b"\x1b[1;1H");
        truncated.on_resize(10, 2);
        assert_eq!(truncated.current_output_extent_row, Some(1));
        truncated.process_input(b"\x1b]133;D;0\x07");
        let id = truncated.command_zones.back().expect("completed block").id;
        assert_eq!(truncated.command_zones.back().unwrap().output_end, Some(2));
        assert_eq!(truncated.zone_output_text(id), None);

        // Growing the buffer later must not bring newly painted rows inside
        // the finalized output range that was truncated by the shrink.
        truncated.on_resize(10, 4);
        truncated.process_input(b"\x1b[4;1HNEW");
        assert_eq!(truncated.zone_output_text(id), None);
    }

    #[test]
    fn osc_133_id_params_correlate_completed_commands() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A;id=jsh-abc.123\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07echo hi\r\n");
        terminal.process_input(b"\x1b]133;C\x07hi\r\n");
        terminal.process_input(b"\x1b]133;D;0\x07");

        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].id.as_deref(), Some("jsh-abc.123"));
        assert!(completed[0].output_available);
        assert!(!completed[0].truncated);
        assert_eq!(completed[0].total_bytes, completed[0].output.len());
        assert_eq!(completed[0].exit_code, Some(0));

        // The id is consumed with its command; the next one must not inherit it.
        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07");
        terminal.note_user_input(b"true\r");
        terminal.process_input(b"true\r\n");
        terminal.process_input(b"\x1b]133;C\x07");
        terminal.process_input(b"\x1b]133;D;exit_code=1\x07");
        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].id, None);
        assert_eq!(completed[0].exit_code, Some(1));
    }

    /// jsh puts all four Start identity slots on one OSC 133 `C` packet:
    /// `id`, `session_id`, `seq` and `started_at_ms`. Its `D` carries the id, a
    /// duration and the cwd it ended in, and nothing else. Durable journal
    /// output may be published only when that whole envelope arrived at `C`.
    /// OSC 9/777 text is the only PTY-authored string frost hands to another
    /// process. The desktop's notification server applies none of the
    /// terminal's display rules, so the sanitisation has to happen here.
    #[test]
    fn osc_notification_fields_are_sanitized_before_they_leave_the_terminal() {
        let app = jterm_core::identity::get().app_name;

        // A bidi override in the rxvt form: reordered "Security Update" and a
        // reordered action word, inside desktop chrome.
        let mut spoofed = super::TerminalState::new(40, 8);
        spoofed.process_input(
            "\x1b]777;notify;\u{202e}Security Update;\u{202e}approve\x07".as_bytes(),
        );
        assert!(spoofed.pending_notifications.is_empty());

        // Controls, and the interlinear annotation controls that draw as
        // nothing, must not become a desktop toast after replacement.
        let mut controls = super::TerminalState::new(40, 8);
        controls.process_input("\x1b]9;build \u{1}done\u{fff9}now\x07".as_bytes());
        assert!(controls.pending_notifications.is_empty());

        // A title that is only whitespace still names the application. A title
        // that was rewritten is refused rather than sent as U+FFFD.
        let mut nameless = super::TerminalState::new(40, 8);
        nameless.process_input("\x1b]777;notify;   ;body\x07".as_bytes());
        assert_eq!(nameless.pending_notifications[0].0, app);
        let mut rewritten = super::TerminalState::new(40, 8);
        rewritten.process_input("\x1b]777;notify;\u{202e};body\x07".as_bytes());
        assert!(rewritten.pending_notifications.is_empty());

        // Both fields stay bounded.
        let mut long = super::TerminalState::new(40, 8);
        let overlong = "x".repeat(2 * jterm_core::parser::MAX_NOTIFICATION_CHARS);
        long.process_input(format!("\x1b]777;notify;{overlong};{overlong}\x07").as_bytes());
        let (title, body) = &long.pending_notifications[0];
        assert_eq!(
            title.chars().count(),
            jterm_core::parser::MAX_NOTIFICATION_CHARS
        );
        assert_eq!(
            body.chars().count(),
            jterm_core::parser::MAX_NOTIFICATION_CHARS
        );
    }

    #[test]
    fn osc_133_start_lifecycle_is_captured_only_from_a_complete_c_packet() {
        // The `D` echoes whatever id the `C` announced, because a mismatched
        // id is a separate refusal already covered elsewhere; what is under
        // test here is the Start envelope alone.
        let run = |c_params: &str, d_id: &str| {
            let mut terminal = super::TerminalState::new(40, 8);
            terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07echo hi\r\n");
            terminal.process_input(format!("\x1b]133;C;{c_params}\x07hi\r\n").as_bytes());
            terminal.process_input(format!("\x1b]133;D;0;{d_id}duration_ms=0\x07").as_bytes());
            terminal.take_completed_commands()
        };

        let complete = concat!(
            "id=jsh-b8c6-1;session_id=probe-session-1;seq=1;",
            "started_at_ms=1788571993465;cmdline_url=echo%20hi"
        );
        let completed = run(complete, "id=jsh-b8c6-1;");
        assert_eq!(completed.len(), 1);
        let lifecycle = completed[0]
            .lifecycle
            .as_ref()
            .expect("a complete C envelope yields a journal capability");
        assert_eq!(lifecycle.id, "jsh-b8c6-1");
        assert_eq!(lifecycle.session_id, "probe-session-1");
        assert_eq!(lifecycle.seq, 1);
        assert_eq!(lifecycle.started_at_ms, 1_788_571_993_465);

        // Each slot is load-bearing. Missing, empty, or ungrammatical, the
        // envelope is incomplete and there is no capability at all — the
        // completion still records normally, it simply cannot be journalled.
        for (partial, d_id) in [
            // no session_id
            (
                "id=jsh-b8c6-1;seq=1;started_at_ms=1788571993465",
                "id=jsh-b8c6-1;",
            ),
            // no seq
            (
                "id=jsh-b8c6-1;session_id=probe-session-1;started_at_ms=1788571993465",
                "id=jsh-b8c6-1;",
            ),
            // no started_at_ms
            (
                "id=jsh-b8c6-1;session_id=probe-session-1;seq=1",
                "id=jsh-b8c6-1;",
            ),
            // no id
            (
                "session_id=probe-session-1;seq=1;started_at_ms=1788571993465",
                "",
            ),
            // a session id outside jsh's grammar is not a session id
            (
                "id=jsh-b8c6-1;session_id=probe/session;seq=1;started_at_ms=1788571993465",
                "id=jsh-b8c6-1;",
            ),
            // an unparseable sequence number is not a sequence number
            (
                "id=jsh-b8c6-1;session_id=probe-session-1;seq=one;started_at_ms=1788571993465",
                "id=jsh-b8c6-1;",
            ),
            // an id the terminal accepts for display but that is outside jsh's
            // narrower journal grammar cannot correlate a durable record
            (
                "id=jsh b8c6;session_id=probe-session-1;seq=1;started_at_ms=1788571993465",
                "id=jsh%20b8c6;",
            ),
        ] {
            let completed = run(partial, d_id);
            assert_eq!(completed.len(), 1, "{partial}");
            assert!(
                completed[0].lifecycle.is_none(),
                "partial Start envelope {partial:?} must not mint a journal capability"
            );
        }
    }

    /// The three Start-only slots are gated on the mark, not merged across the
    /// lifecycle. A `D` that supplies them is naming a Start this terminal
    /// never observed, and an `A`/`B` that supplies them is naming one that
    /// has not begun.
    #[test]
    fn osc_133_start_identity_slots_are_ignored_on_every_mark_but_c() {
        let identity = "session_id=probe-session-1;seq=1;started_at_ms=1788571993465";
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(format!("\x1b]133;A;{identity}\x07$ ").as_bytes());
        terminal.process_input(format!("\x1b]133;B;{identity}\x07echo hi\r\n").as_bytes());
        terminal.process_input(b"\x1b]133;C;id=jsh-b8c6-1\x07hi\r\n");
        terminal.process_input(format!("\x1b]133;D;0;id=jsh-b8c6-1;{identity}\x07").as_bytes());

        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].id.as_deref(), Some("jsh-b8c6-1"));
        assert!(
            completed[0].lifecycle.is_none(),
            "identity slots outside C must never assemble a lifecycle"
        );
    }

    /// Repeated keys used to be last-wins, so PTY output could retract a
    /// truncation disclosure, choose between two contradictory directories, or
    /// pick which of two exit statuses a block committed to. Core's parser
    /// fails closed on a repeated slot and so does this decoder.
    #[test]
    fn osc_133_repeated_metadata_slots_fail_closed() {
        // A second `cmd_truncated` cannot turn a known-truncated command back
        // into an apparently complete one.
        let mut retracted = super::TerminalState::new(40, 8);
        retracted.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07echo hi\r\n");
        retracted
            .process_input(b"\x1b]133;C;cmdline_url=echo%20hi;cmd_truncated=1;cmd_truncated=0\x07");
        retracted.process_input(b"\x1b]133;D;0\x07");
        assert!(retracted.command_zones[0].command_truncated);
        assert!(retracted.take_completed_commands().is_empty());

        // Two contradictory directories name no directory.
        let mut two_cwds = super::TerminalState::new(40, 8);
        two_cwds.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07pwd\r\n");
        two_cwds.process_input(b"\x1b]133;C;cwd_url=%2Ftmp;cwd_url=%2Fetc\x07");
        two_cwds.process_input(b"\x1b]133;D;0\x07");
        assert_eq!(two_cwds.command_zones[0].cwd, None);

        // A repeated session id leaves no Start identity.
        let mut two_sessions = super::TerminalState::new(40, 8);
        two_sessions.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07echo hi\r\n");
        two_sessions.process_input(
            b"\x1b]133;C;id=jsh-1;session_id=probe-session-1;session_id=probe-session-1;seq=1;started_at_ms=17\x07",
        );
        two_sessions.process_input(b"\x1b]133;D;0;id=jsh-1\x07");
        let completed = two_sessions.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert!(completed[0].lifecycle.is_none());

        // A `D` naming the execution twice is as ambiguous as naming it wrong,
        // and an ambiguous id may not close the live block.
        let mut two_ids = super::TerminalState::new(40, 8);
        two_ids.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07echo hi\r\n");
        two_ids.process_input(b"\x1b]133;C;id=jsh-1\x07hi\r\n");
        two_ids.process_input(b"\x1b]133;D;0;id=jsh-1;id=jsh-1\x07");
        assert!(two_ids.is_command_running());
        assert!(two_ids.take_completed_commands().is_empty());
        two_ids.process_input(b"\x1b]133;D;0;id=jsh-1\x07");
        assert_eq!(two_ids.take_completed_commands().len(), 1);
    }

    /// The outcome slot is decoded the way core's `parse_osc133_exit_status`
    /// decodes it: a second slot is ambiguous even when one of the two values
    /// is malformed, and a malformed `exit=` occupies the slot rather than
    /// deferring to whatever field comes next.
    #[test]
    fn osc_133_contradictory_exit_slots_report_unknown() {
        let exit_for = |d_params: &str| {
            let mut terminal = super::TerminalState::new(40, 8);
            terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07echo hi\r\n");
            terminal.process_input(b"\x1b]133;C;cmdline_url=echo%20hi\x07hi\r\n");
            terminal.process_input(format!("\x1b]133;D;{d_params}\x07").as_bytes());
            terminal.command_zones[0].exit_code
        };

        assert_eq!(exit_for("0"), Some(0));
        assert_eq!(exit_for("0;id=jsh-1;duration_ms=5"), Some(0));
        assert_eq!(exit_for("exit_code=1"), Some(1));
        // A failed block must not render green because a second slot claimed
        // success.
        assert_eq!(exit_for("1;exit=0"), None);
        assert_eq!(exit_for("exit=0;exit_status=1"), None);
        // The malformed slot is still the slot the producer chose to send.
        assert_eq!(exit_for("exit=x;1"), None);
        assert_eq!(exit_for("exit=x"), None);
    }

    /// `cwd_url` on `D` is jsh's cwd AFTER the command ran, so a command that
    /// changed directory reports its destination there. Overwriting `C`'s cwd
    /// with it labelled every such block with the wrong directory, and that
    /// value reaches the block menu, the Markdown export and the agent prompt.
    #[test]
    fn osc_133_d_cwd_only_fills_a_cwd_the_start_never_reported() {
        let mut changed_directory = super::TerminalState::new(40, 8);
        changed_directory.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07cd /tmp\r\n");
        changed_directory
            .process_input(b"\x1b]133;C;cmdline_url=cd%20%2Ftmp;cwd_url=%2Fhome%2Fu%2Fproj\x07");
        changed_directory.process_input(b"\x1b]133;D;0;cwd_url=%2Ftmp\x07");
        assert_eq!(
            changed_directory.command_zones[0].cwd.as_deref(),
            Some("/home/u/proj"),
            "the block must name the directory the command RAN in"
        );
        assert_eq!(
            changed_directory.take_completed_commands()[0]
                .command_cwd
                .as_deref(),
            Some("/home/u/proj")
        );

        // A shell that reports its cwd only on `D` still gets one: this is
        // fill-only, not a refusal.
        let mut d_only = super::TerminalState::new(40, 8);
        d_only.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07pwd\r\n\x1b]133;C\x07");
        d_only.process_input(b"\x1b]133;D;0;cwd_url=%2Ftmp\x07");
        assert_eq!(d_only.command_zones[0].cwd.as_deref(), Some("/tmp"));
        assert_eq!(d_only.take_completed_commands()[0].command_cwd, None);
    }

    #[test]
    fn completion_command_cwd_is_frozen_before_running_directory_changes() {
        for finish in ["\x1b]133;D;0;cwd=/destination\x07", "\x1b]133;A\x07"] {
            let mut terminal = super::TerminalState::new(80, 24);
            terminal.process_batch(
                b"\x1b]133;A\x07$ \x1b]133;B\x07cargo test\r\n\x1b]133;C;cwd=/source\x07",
            );
            terminal.process_batch(b"\x1b]7;file://localhost/destination\x07");
            terminal.process_batch(finish.as_bytes());
            let completed = terminal.take_completed_commands();
            assert_eq!(completed.len(), 1);
            assert_eq!(completed[0].command_cwd.as_deref(), Some("/source"));
            assert!(terminal.take_completed_commands().is_empty());
        }
    }

    #[test]
    fn organism_idle_directory_uses_the_finished_shell_location_without_rewriting_start() {
        let mut terminal = TerminalState::new(80, 24);
        terminal.process_batch(b"\x1b]133;A;cwd=/source\x07$ \x1b]133;B\x07");
        assert_eq!(terminal.organism_idle_working_dir(), Some("/source"));
        terminal.process_batch(b"cd /destination\r\n\x1b]133;C;cwd=/source\x07");
        assert_eq!(terminal.organism_idle_working_dir(), None);
        terminal.process_batch(b"\x1b]133;D;0;cwd=/destination\x07\x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(terminal.organism_idle_working_dir(), Some("/destination"));
        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].command_cwd.as_deref(), Some("/source"));
    }

    #[test]
    fn organism_idle_directory_never_reuses_sticky_osc7_after_work_or_alt_screen() {
        let mut terminal = TerminalState::new(80, 24);
        terminal.process_batch(b"\x1b]7;file://localhost/source\x07\x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(terminal.organism_idle_working_dir(), Some("/source"));
        terminal.process_batch(
            b"cd /destination\r\n\x1b]133;C\x07\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07",
        );
        assert_eq!(terminal.current_working_dir(), Some("/source"));
        assert_eq!(terminal.organism_idle_working_dir(), None);
        terminal.process_batch(b"\x1b]7;file://localhost/destination\x07");
        assert_eq!(terminal.organism_idle_working_dir(), Some("/destination"));
        terminal.process_batch(b"\x1b[?1049h\x1b[?1049l");
        assert_eq!(terminal.organism_idle_working_dir(), None);
        assert_eq!(terminal.current_working_dir(), Some("/destination"));
        terminal.process_batch(b"run\r\n\x1b]133;C\x07\x1b]7;file://localhost/child-directory\x07\x1b]133;A\x07$ \x1b]133;B\x07");
        // Output-time cwd and a missing D never prove the next prompt's cwd.
        assert_eq!(terminal.organism_idle_working_dir(), None);
    }

    #[test]
    fn organism_idle_directory_rejects_invalid_remote_relative_and_stale_end_metadata() {
        for invalid in [
            "\x1b]7;file://definitely-remote.invalid/remote\x07",
            "\x1b]133;A;cwd=/first;cwd=/second\x07$ \x1b]133;B\x07",
            "\x1b]133;A;cwd=relative\x07$ \x1b]133;B\x07",
            "\x1b]133;A;cwd=/bad%0Apath\x07$ \x1b]133;B\x07",
        ] {
            let mut terminal = TerminalState::new(80, 24);
            terminal.process_batch(b"\x1b]133;A;cwd=/source\x07$ \x1b]133;B\x07");
            assert_eq!(terminal.organism_idle_working_dir(), Some("/source"));
            terminal.process_batch(invalid.as_bytes());
            assert_eq!(terminal.organism_idle_working_dir(), None, "{invalid:?}");
        }
        let mut terminal = TerminalState::new(80, 24);
        terminal.process_batch(b"\x1b]133;A;cwd=/source\x07$ \x1b]133;B\x07run\r\n\x1b]133;C;id=current;cwd=/source\x07");
        terminal.process_batch(b"\x1b]133;D;0;id=stale;cwd=/wrong\x07");
        assert!(terminal.is_command_running());
        assert_eq!(terminal.organism_idle_working_dir(), None);
        terminal
            .process_batch(b"\x1b]133;D;0;id=current;cwd=/right\x07\x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(terminal.organism_idle_working_dir(), Some("/right"));
    }

    #[test]
    fn organism_idle_directory_bounds_storage_at_every_metadata_boundary() {
        for length in [2048, 2049] {
            let cwd = format!("/{}", "x".repeat(length - 1));
            let expected = (length <= 2048).then_some(cwd.as_str());
            for (source, report) in [
                ("OSC 7", format!("\x1b]7;file://localhost{cwd}\x07")),
                (
                    "OSC 133 A",
                    format!("\x1b]133;A;cwd={cwd}\x07$ \x1b]133;B\x07"),
                ),
                (
                    "OSC 133 B",
                    format!("\x1b]133;A\x07$ \x1b]133;B;cwd={cwd}\x07"),
                ),
                (
                    "OSC 133 D",
                    format!("run\r\n\x1b]133;C;cwd=/source\x07\x1b]133;D;0;cwd={cwd}\x07\x1b]133;A\x07$ \x1b]133;B\x07"),
                ),
            ] {
                let mut terminal = TerminalState::new(80, 24);
                terminal.process_batch(b"\x1b]133;A;cwd=/source\x07$ \x1b]133;B\x07");
                terminal.process_batch(report.as_bytes());
                assert_eq!(
                    terminal.organism_idle_cwd.as_deref(),
                    expected,
                    "stored {source} cwd with {length} bytes"
                );
                assert_eq!(
                    terminal.organism_idle_working_dir(),
                    expected,
                    "idle {source} cwd with {length} bytes"
                );
            }
        }
    }

    #[test]
    fn completion_command_cwd_never_guesses_from_current_directory() {
        let mut terminal = super::TerminalState::new(80, 24);
        terminal.process_batch(b"\x1b]7;file://localhost/current\x07\x1b]133;A\x07$ \x1b]133;B\x07cargo test\r\n\x1b]133;C\x07\x1b]133;D;0\x07");
        assert_eq!(terminal.command_zones[0].cwd.as_deref(), Some("/current"));
        assert_eq!(terminal.take_completed_commands()[0].command_cwd, None);
    }

    #[test]
    fn coalesced_completions_keep_each_commands_own_cwd() {
        let mut terminal = super::TerminalState::new(80, 24);
        terminal.process_batch(b"\x1b]133;A\x07$ \x1b]133;B\x07cargo test\r\n\x1b]133;C;cwd=/first\x07\x1b]133;D;1;cwd=/destination\x07\x1b]133;A\x07$ \x1b]133;B\x07cargo test\r\n\x1b]133;C;cwd=/second\x07\x1b]133;D;0\x07");
        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 2);
        assert_eq!(completed[0].command_cwd.as_deref(), Some("/first"));
        assert_eq!(completed[1].command_cwd.as_deref(), Some("/second"));
    }

    #[test]
    fn invalid_later_command_cwd_retires_earlier_prompt_location() {
        for invalid in [
            "cwd=".to_owned(),
            "cwd=/first;cwd=/second".to_owned(),
            format!("cwd=/{}", "x".repeat(4096)),
        ] {
            for mark in ["B", "C"] {
                let mut terminal = super::TerminalState::new(80, 24);
                terminal.process_batch(b"\x1b]133;A;cwd=/previous\x07$ ");
                if mark == "B" {
                    terminal.process_batch(
                        format!("\x1b]133;B;{invalid}\x07cargo test\r\n\x1b]133;C\x07").as_bytes(),
                    );
                } else {
                    terminal.process_batch(
                        format!("\x1b]133;B\x07cargo test\r\n\x1b]133;C;{invalid}\x07").as_bytes(),
                    );
                }
                terminal.process_batch(b"\x1b]133;D;0;cwd=/destination\x07");
                assert_eq!(terminal.take_completed_commands()[0].command_cwd, None);
            }
        }
    }

    /// All four command spellings name the same slot and all four are
    /// percent-encoded. The bare `command=` used to be taken verbatim, so a
    /// command containing `%20` was recorded with the escape still in it while
    /// `cmdline_url` carrying identical bytes decoded correctly.
    #[test]
    fn osc_133_command_metadata_decodes_every_alias() {
        for field in [
            "cmdline_url=echo%20a%20b",
            "command_url=echo%20a%20b",
            "command=echo%20a%20b",
            "cmdline=echo%20a%20b",
        ] {
            let mut terminal = super::TerminalState::new(40, 8);
            terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07\r\n");
            terminal.process_input(format!("\x1b]133;C;{field}\x07out\r\n").as_bytes());
            terminal.process_input(b"\x1b]133;D;0\x07");
            assert_eq!(
                terminal.command_zones[0].command.as_deref(),
                Some("echo a b"),
                "{field}"
            );
            assert!(terminal.command_zones[0].command_exact, "{field}");
        }
    }

    /// OSC 133 text was filtered for control characters only, then rendered
    /// raw in the block menu and the export. U+FFF9 and the bidi overrides are
    /// not control characters but draw as nothing (or as reversed text) in
    /// this family's grids, so a path or command spelled with one displays as
    /// something other than what it names.
    #[test]
    fn osc_133_metadata_refuses_terminal_invisible_characters() {
        // %EF%BF%B9 is U+FFF9 INTERLINEAR ANNOTATION ANCHOR; %E2%80%AE is
        // U+202E RIGHT-TO-LEFT OVERRIDE.
        let mut cwd = super::TerminalState::new(40, 8);
        cwd.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07pwd\r\n");
        cwd.process_input(b"\x1b]133;C;cwd_url=%2Ftmp%EF%BF%B9\x07");
        cwd.process_input(b"\x1b]133;D;0\x07");
        assert_eq!(cwd.command_zones[0].cwd, None);

        let mut command = super::TerminalState::new(40, 8);
        command.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07\r\n");
        command.process_input(b"\x1b]133;C;cmdline_url=echo%E2%80%AEhi\x07out\r\n");
        command.process_input(b"\x1b]133;D;0\x07");
        assert!(!command.command_zones[0].command_exact);
        assert!(command.command_zones[0]
            .command
            .as_deref()
            .is_none_or(|text| !text.contains('\u{202e}')));

        // A spoofed execution id cannot correlate: the C leaves no start id,
        // so nothing downstream can be keyed on the ambiguous spelling.
        let mut id = super::TerminalState::new(40, 8);
        id.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07echo hi\r\n");
        id.process_input(b"\x1b]133;C;id=jsh%EF%BF%B91\x07hi\r\n");
        id.process_input(b"\x1b]133;D;0\x07");
        let completed = id.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].id, None);
        assert!(completed[0].lifecycle.is_none());

        // %EF%BF%BD is U+FFFD; a neutralized cwd or command must not be retained.
        let mut replaced_cwd = super::TerminalState::new(40, 8);
        replaced_cwd.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07pwd\r\n");
        replaced_cwd.process_input(b"\x1b]133;C;cwd_url=%2Ftmp%EF%BF%BD\x07");
        replaced_cwd.process_input(b"\x1b]133;D;0\x07");
        assert_eq!(replaced_cwd.command_zones[0].cwd, None);

        let mut replaced_command = super::TerminalState::new(40, 8);
        replaced_command.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07\r\n");
        replaced_command.process_input(b"\x1b]133;C;cmdline_url=echo%EF%BF%BDhi\x07out\r\n");
        replaced_command.process_input(b"\x1b]133;D;0\x07");
        assert!(replaced_command.command_zones[0]
            .command
            .as_deref()
            .is_none_or(|text| !text.contains('\u{fffd}')));
    }

    #[test]
    fn osc_133_duration_spans_command_execution() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07make\r\n");
        terminal.process_input(b"\x1b]133;C\x07building\r\n");
        terminal.process_input(b"\x1b]133;D;0\x07");

        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert!(completed[0].duration_ms.is_some());

        // Without a `C` there is no execution lifecycle at all: D is ignored
        // and cannot mint an empty record or inherit the previous duration.
        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07");
        terminal.note_user_input(b"true\r");
        terminal.process_input(b"true\r\n");
        terminal.process_input(b"\x1b]133;D;0\x07");
        assert!(terminal.take_completed_commands().is_empty());
        assert_eq!(terminal.command_zones.len(), 1);
    }

    #[test]
    fn osc_133_inside_the_alt_screen_creates_no_zone() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b[?1049h");
        assert!(terminal.is_alt_buffer_active());
        // A full lifecycle emitted while a full-screen app owns the grid is
        // dropped entirely (ember's semantic): no zone, no agent record.
        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07make\r\n");
        terminal.process_input(b"\x1b]133;C\x07building\r\n");
        terminal.process_input(b"\x1b]133;D;1\x07");
        assert!(terminal.command_zones.is_empty());
        assert!(terminal.take_completed_commands().is_empty());
        assert!(!terminal.is_command_running());

        // Back on the primary screen, a fresh lifecycle records normally.
        terminal.process_input(b"\x1b[?1049l");
        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07echo hi\r\n");
        terminal.process_input(b"\x1b]133;C\x07hi\r\n");
        terminal.process_input(b"\x1b]133;D;0\x07");
        assert_eq!(terminal.command_zones.len(), 1);
        assert_eq!(
            terminal.command_zones[0].command.as_deref(),
            Some("echo hi")
        );
        assert_eq!(terminal.command_zones[0].exit_code, Some(0));
    }

    #[test]
    fn osc_133_zone_survives_a_mid_lifecycle_alt_screen_detour() {
        // The guard's promise: a zone opened on the primary screen keeps its
        // pending ZoneState across an alt-screen detour (vim mid-command) and
        // finalizes normally when `D` arrives back on the primary screen.
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07vim notes\r\n");
        terminal.process_input(b"\x1b]133;C\x07");
        assert!(terminal.is_command_running());

        // The app takes over the alt screen and paints freely; none of it
        // may disturb the pending primary-screen zone.
        terminal.process_input(b"\x1b[?1049h");
        assert!(terminal.is_alt_buffer_active());
        terminal.process_input(b"~ full screen ui\r\nmore ui\r\n");

        terminal.process_input(b"\x1b[?1049l");
        assert!(!terminal.is_alt_buffer_active());
        terminal.process_input(b"\x1b]133;D;0\x07");

        assert_eq!(terminal.command_zones.len(), 1);
        let zone = &terminal.command_zones[0];
        assert_eq!(zone.command.as_deref(), Some("vim notes"));
        assert_eq!(zone.exit_code, Some(0));
        // Rows were all captured on the primary screen: prompt row 0,
        // command row 0 (typed on the prompt line), output from row 1, and
        // the closing row wherever the primary cursor was restored to.
        assert_eq!(zone.prompt_start, 0);
        assert_eq!(zone.command_start, Some(0));
        assert_eq!(zone.output_start, Some(1));
        assert!(zone.output_end.is_some());
        assert!(zone.output_end >= zone.output_start);
        assert!(!terminal.is_command_running());
    }

    #[test]
    fn osc_133_d_during_alt_screen_is_dropped_and_the_next_prompt_starts_clean() {
        // A `D` that arrives WHILE the alt screen is active is still dropped
        // (its row would be computed against the alt grid), so the exit code
        // is lost — but the zone itself no longer is: the next primary-screen
        // `A` finalizes the pending lifecycle as Unknown (v3's stale-Running
        // rule) instead of v2's silent discard.
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07vim notes\r\n");
        terminal.process_input(b"\x1b]133;C\x07");
        terminal.process_input(b"\x1b[?1049h");
        terminal.process_input(b"\x1b]133;D;1\x07"); // dropped: alt is active
        assert!(terminal.command_zones.is_empty());
        assert!(terminal.take_completed_commands().is_empty());

        // Back on the primary screen, the next `A` closes the stale zone
        // (exit honestly unreported) and resets every per-command field; the
        // next lifecycle records cleanly beside it.
        terminal.process_input(b"\x1b[?1049l");
        terminal.process_input(b"\x1b]133;A\x07$ ");
        assert_eq!(terminal.command_zones.len(), 1);
        assert_eq!(
            terminal.command_zones[0].command.as_deref(),
            Some("vim notes")
        );
        assert_eq!(terminal.command_zones[0].exit_code, None);
        assert!(!terminal.is_command_running());
        let inferred = terminal.take_completed_commands();
        assert_eq!(inferred.len(), 1);
        assert_eq!(
            inferred[0].completion_provenance,
            crate::block_mode::CompletionProvenance::BoundaryInferred
        );
        terminal.process_input(b"\x1b]133;B\x07echo hi\r\n");
        terminal.process_input(b"\x1b]133;C\x07hi\r\n");
        terminal.process_input(b"\x1b]133;D;0\x07");
        assert_eq!(terminal.command_zones.len(), 2);
        let zone = &terminal.command_zones[1];
        assert_eq!(zone.command.as_deref(), Some("echo hi"));
        assert_eq!(zone.exit_code, Some(0));
        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].command, "echo hi");
        assert!(!terminal.is_command_running());
    }

    #[test]
    fn osc_133_shell_reported_duration_beats_local_timing() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07make\r\n");
        terminal.process_input(b"\x1b]133;C\x07building\r\n");
        terminal.process_input(b"\x1b]133;D;0;duration_ms=4200\x07");
        assert_eq!(terminal.command_zones[0].duration_ms, Some(4_200));
        assert_eq!(
            terminal.take_completed_commands()[0].duration_ms,
            Some(4_200)
        );

        // A D without C is not a command lifecycle, even if it carries a
        // duration-looking parameter.
        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07");
        terminal.note_user_input(b"true\r");
        terminal.process_input(b"true\r\n");
        terminal.process_input(b"\x1b]133;D;exit=0;duration=7\x07");
        assert_eq!(terminal.command_zones.len(), 1);

        // Local timing remains the fallback when no param arrives.
        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07ls\r\n");
        terminal.process_input(b"\x1b]133;C\x07f\r\n");
        terminal.process_input(b"\x1b]133;D;0\x07");
        assert!(terminal.command_zones[1].duration_ms.is_some());
    }

    #[test]
    fn osc_133_cmd_truncated_param_marks_the_zone() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07ls\r\n");
        terminal.process_input(b"\x1b]133;C;cmd_truncated=1\x07f\r\n");
        terminal.process_input(b"\x1b]133;D;0\x07");
        assert!(terminal.command_zones[0].command_truncated);

        // The flag does not leak into the next lifecycle, and only truthy
        // spellings set it.
        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07ls\r\n");
        terminal.process_input(b"\x1b]133;C;cmd_truncated=0\x07f\r\n");
        terminal.process_input(b"\x1b]133;D;0\x07");
        assert!(!terminal.command_zones[1].command_truncated);

        // The alternate spelling on `D` is honored too.
        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07ls\r\n");
        terminal.process_input(b"\x1b]133;C\x07f\r\n");
        terminal.process_input(b"\x1b]133;D;0;command_truncated=true\x07");
        assert!(terminal.command_zones[2].command_truncated);
    }

    #[test]
    fn osc_133_cwd_param_is_decoded_capped_and_control_checked() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07ls\r\n");
        terminal.process_input(b"\x1b]133;C;cwd_url=%2Ftmp%2Fmy%20dir\x07f\r\n");
        terminal.process_input(b"\x1b]133;D;0\x07");
        assert_eq!(
            terminal.command_zones[0].cwd.as_deref(),
            Some("/tmp/my dir")
        );

        // A control character in the decoded value rejects the whole param
        // (falling back to the OSC 7 cwd — none here).
        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07ls\r\n");
        terminal.process_input(b"\x1b]133;C;cwd=%2Ftmp%0Aevil\x07f\r\n");
        terminal.process_input(b"\x1b]133;D;0\x07");
        assert_eq!(terminal.command_zones[1].cwd, None);

        // An over-cap (16 KiB) value is rejected rather than half-decoded.
        let oversized = format!("C;cwd={}", "a".repeat(16 * 1024 + 1));
        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07ls\r\n");
        terminal.handle_osc_133(&oversized, None);
        terminal.process_input(b"\x1b]133;D;0\x07");
        assert_eq!(terminal.command_zones[2].cwd, None);

        // Without any OSC 133 cwd param, the OSC 7 cwd fills in.
        terminal.process_input(b"\x1b]7;file://localhost/srv\x07");
        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07ls\r\n");
        terminal.process_input(b"\x1b]133;C\x07f\r\n");
        terminal.process_input(b"\x1b]133;D;0\x07");
        assert_eq!(terminal.command_zones[3].cwd.as_deref(), Some("/srv"));

        // Invalid OSC 7 updates leave the last valid directory intact. Every
        // subsequent zone inherits that safe directory, never the bad value.
        terminal.process_input(b"\x1b]7;file://localhost/tmp%0Aevil\x07");
        assert_eq!(terminal.current_working_dir(), Some("/srv"));
        terminal.process_input(b"\x1b]133;A\x07$ ");
        terminal.process_input(b"\x1b]133;B\x07ls\r\n");
        terminal.process_input(b"\x1b]133;C\x07f\r\n");
        terminal.process_input(b"\x1b]133;D;0\x07");
        assert_eq!(terminal.command_zones[4].cwd.as_deref(), Some("/srv"));
    }

    #[test]
    fn rows_text_flags_only_real_row_dropping_truncation() {
        let mut terminal = super::TerminalState::new(10, 4);
        terminal.process_input(b"aaaa\r\nbbbb\r\ncccc\r\n");
        // A cap that cannot hold every row drops whole rows and says so.
        let (text, capped) = terminal.rows_text(0, 3, 4);
        assert_eq!(text, "aaaa");
        assert!(capped);
        // A roomy cap is not truncation…
        let (text, capped) = terminal.rows_text(0, 3, 1024);
        assert_eq!(text, "aaaa\nbbbb\ncccc");
        assert!(!capped);
        // …and neither is a cap reached exactly on the final row.
        let (text, capped) = terminal.rows_text(0, 3, 14);
        assert_eq!(text, "aaaa\nbbbb\ncccc");
        assert!(!capped);
    }

    #[test]
    fn completed_command_uses_the_extractor_truncation_flag() {
        const CAP: usize = 256 * 1024;
        let metadata = || super::CompletedCommandMetadata {
            exit_code: Some(0),
            duration_ms: None,
            command_cwd: None,
            execution_id: None,
            lifecycle: None,
            agent_generation: None,
            completion_provenance: crate::block_mode::CompletionProvenance::ShellReported,
        };

        // The next whole row does not fit, so extraction is capped while the
        // retained prefix itself remains strictly smaller than the byte cap.
        let mut row_dropped = super::TerminalState::new(1024, 256);
        for row in 0..256 {
            for cell in &mut row_dropped.vt.screen.grid[row] {
                cell.character = 'x';
            }
        }
        let (prefix, capped) = row_dropped.rows_text(0, 256, CAP);
        assert!(capped);
        assert!(prefix.len() < CAP);
        row_dropped.current_command_text = Some("cmd".to_string());
        row_dropped.record_completed_command(0, 0, Some((0, 256, 0)), metadata());
        assert!(row_dropped.take_completed_commands()[0].truncated);

        // Conversely, a complete extraction may occupy exactly the cap. Its
        // length alone must not turn it into a false truncation report.
        let mut exact = super::TerminalState::new(1024, 64);
        for row in 0..63 {
            for cell in &mut exact.vt.screen.grid[row] {
                cell.character = '\u{1f600}';
            }
        }
        for cell in exact.vt.screen.grid[63].iter_mut().take(1008) {
            cell.character = '\u{1f600}';
        }
        exact.vt.screen.grid[63][1008].character = 'x';
        let (text, capped) = exact.rows_text(0, 64, CAP);
        assert_eq!(text.len(), CAP);
        assert!(!capped);
        exact.current_command_text = Some("cmd".to_string());
        exact.record_completed_command(0, 0, Some((0, 64, 0)), metadata());
        assert!(!exact.take_completed_commands()[0].truncated);
    }

    #[test]
    fn agent_prompt_requires_idle_fresh_and_empty_osc_133_input() {
        use super::AgentPromptStatus;

        let mut terminal = super::TerminalState::new(40, 8);
        assert_eq!(
            terminal.agent_prompt_status(),
            AgentPromptStatus::ShellIntegrationUnavailable
        );

        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(terminal.agent_prompt_status(), AgentPromptStatus::Ready);

        // Local input blocks approval immediately, before PTY echo arrives.
        terminal.note_user_input(b"typed but not echoed");
        assert_eq!(
            terminal.agent_prompt_status(),
            AgentPromptStatus::InputNotEmpty
        );

        // A fresh prompt clears the local-input taint, but visible command
        // text is independently detected even without note_user_input.
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07typed");
        assert_eq!(
            terminal.agent_prompt_status(),
            AgentPromptStatus::InputNotEmpty
        );
        terminal.process_input(b"\r\n\x1b]133;C\x07");
        assert_eq!(terminal.agent_prompt_status(), AgentPromptStatus::Busy);
    }

    #[test]
    fn window_close_prompt_accepts_right_decoration_without_authorizing_agent() {
        let mut terminal = super::TerminalState::new(40, 8);
        assert!(!terminal.window_close_prompt_ready());
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n\x1b]133;C\x07");
        assert!(!terminal.window_close_prompt_ready());
        terminal.process_input(
            b"\x1b]133;D;130\x07\r\n\x1b]133;A\x07$ \x1b]133;B\x07\x1b[30G4.9s\x1b[3G",
        );
        assert_eq!(
            terminal.agent_prompt_status(),
            super::AgentPromptStatus::InputNotEmpty
        );
        assert!(
            !terminal.live_activity_facts().prompt_ready,
            "the former close predicate mistook the right decoration for command input"
        );
        assert!(terminal.window_close_prompt_ready());
        assert_eq!(
            terminal.agent_prompt_status(),
            super::AgentPromptStatus::InputNotEmpty,
            "window closing must not authorize model/Agent input"
        );
        terminal.process_input(b"\x1b[?1049h");
        assert!(
            !terminal.window_close_prompt_ready(),
            "alternate screen is not an idle prompt"
        );
    }

    #[test]
    fn window_close_prompt_keeps_unseen_submit_and_typeahead_owned() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        assert!(terminal.window_close_prompt_ready());
        terminal.note_user_input(b"read value\r");
        assert!(
            !terminal.window_close_prompt_ready(),
            "submit must block before its echo or C"
        );
        terminal.process_input(b"read value\r\n\x1b]133;C\x07");
        assert!(
            !terminal.window_close_prompt_ready(),
            "a same-root builtin is still work"
        );
        terminal.note_user_input(b"queued");
        terminal.process_input(b"\x1b]133;D;0\x07\r\n\x1b]133;A\x07$ \x1b]133;B\x07");
        assert!(
            !terminal.window_close_prompt_ready(),
            "typeahead survives the new prompt before echo"
        );
        terminal.note_user_input(b"\x03");
        terminal.process_input(b"^C\r\n\x1b]133;A\x07$ \x1b]133;B\x07\x1b[30G4.9s\x1b[3G");
        assert!(
            terminal.window_close_prompt_ready(),
            "real cancellation and a fresh prompt clear input ownership"
        );
    }

    #[test]
    fn protocol_replies_taint_current_or_next_prompt_before_echo() {
        use super::AgentPromptStatus;

        let mut idle = super::TerminalState::new(40, 8);
        idle.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        idle.note_protocol_response();
        assert_eq!(idle.agent_prompt_status(), AgentPromptStatus::InputNotEmpty);
        idle.process_input(b"reply\x1b]133;A\x07");
        assert!(idle.command_zones.is_empty());

        let mut running = super::TerminalState::new(40, 8);
        running.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n\x1b]133;C\x07out\r\n");
        running.note_protocol_response();
        running.process_input(b"\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(
            running.agent_prompt_status(),
            AgentPromptStatus::InputNotEmpty
        );
    }

    #[test]
    fn agent_arm_rejects_visual_spoofing_at_the_terminal_boundary() {
        use super::AgentPromptStatus;

        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(
            terminal.arm_agent_execution(1, "printf safe\u{202e}hidden"),
            Err(AgentPromptStatus::UnsafeCommand)
        );
        assert_eq!(terminal.agent_prompt_status(), AgentPromptStatus::Ready);
    }

    #[test]
    fn live_activity_observes_prompt_agent_submission_running_and_completion_boundaries() {
        use jterm_core::organism_live::LiveActivityKnowledge as K;
        let mut terminal = TerminalState::new(40, 8);
        assert_eq!(terminal.live_activity_facts().knowledge(), K::Unknown);
        terminal.process_input(b"\x1b]133;A\x07$ ");
        assert_eq!(terminal.live_activity_facts().knowledge(), K::Unknown);
        terminal.process_input(b"\x1b]133;B\x07");
        assert_eq!(terminal.live_activity_facts().knowledge(), K::KnownIdle);
        terminal.arm_agent_execution(41, "ls -la").unwrap();
        // Existing Ready alone is not sufficient before the delayed C arrives.
        assert_eq!(terminal.agent_prompt_status(), AgentPromptStatus::Ready);
        assert_eq!(terminal.live_activity_facts().knowledge(), K::Unknown);
        terminal.process_input(b"ls -la\r\n\x1b]133;C;id=run-1\x07out\r\n");
        assert_eq!(terminal.live_activity_facts().knowledge(), K::Busy);
        terminal.process_input(b"\x1b]133;D;0;id=run-1\x07");
        assert!(!terminal.is_command_running());
        assert_eq!(terminal.live_activity_facts().knowledge(), K::Unknown);
        terminal.process_input(b"\x1b]133;A\x07$ ");
        assert_eq!(terminal.live_activity_facts().knowledge(), K::Unknown);
        terminal.process_input(b"\x1b]133;B\x07");
        assert_eq!(terminal.live_activity_facts().knowledge(), K::KnownIdle);
    }

    #[test]
    fn live_activity_prompt_restart_retires_pointer_before_next_prompt() {
        use jterm_core::organism_daily::PreviewPose;
        use jterm_core::organism_live::{LiveAttention, LiveAttentionEvent, LiveAttentionInput};
        use std::time::Duration;
        let mut terminal = TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        let mut live = LiveAttention::default();
        live.set_owner(Some(1));
        let mut input = LiveAttentionInput {
            base_context: PreviewPose::Calm.context(),
            hard_eligible: true,
            hover_available: true,
            pointer_inside: true,
            activity: terminal.live_activity_facts().knowledge(),
        };
        let ticket = live.entry_offer().unwrap();
        live.advance(
            Duration::ZERO,
            &1,
            input,
            LiveAttentionEvent::PointerEntered { ticket },
        )
        .unwrap();
        terminal.process_input(b"\r\n\x1b]133;A\x07$ ");
        assert!(!terminal.is_command_running());
        input.activity = terminal.live_activity_facts().knowledge();
        let lost = live
            .advance(
                Duration::from_millis(599),
                &1,
                input,
                LiveAttentionEvent::Reconcile,
            )
            .unwrap();
        assert!(lost.candidate.is_none());
        terminal.process_input(b"\x1b]133;B\x07");
        input.activity = terminal.live_activity_facts().knowledge();
        let next = live
            .advance(
                Duration::from_millis(601),
                &1,
                input,
                LiveAttentionEvent::Reconcile,
            )
            .unwrap();
        assert!(next.candidate.is_none());
        assert!(next.active.is_none());
        assert_eq!(next.entry, Some(ticket));
    }

    #[test]
    fn live_activity_keeps_local_edits_and_future_prompt_typeahead_unknown() {
        use jterm_core::organism_live::LiveActivityKnowledge as K;
        let mut terminal = TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        terminal.note_user_input(b"echo x\rnext");
        assert_eq!(terminal.live_activity_facts().knowledge(), K::Unknown);
        terminal.process_input(b"echo x\r\n\x1b]133;C\x07x\r\n\x1b]133;D;0\x07");
        assert_eq!(terminal.live_activity_facts().knowledge(), K::Unknown);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(terminal.live_activity_facts().knowledge(), K::Unknown);
    }

    #[test]
    fn agent_completion_uses_exact_command_generation_and_execution_id_once() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        terminal
            .arm_agent_execution(41, "ls -la")
            .expect("fresh prompt is ready");
        terminal
            .process_input(b"ls -la\r\n\x1b]133;C;id=jsh-41;cmdline_url=ls%20-la\x07total 0\r\n");

        // A D with a different id cannot steal the armed execution.
        terminal.process_input(b"\x1b]133;D;0;id=spoof\x07");
        assert!(terminal.take_completed_commands().is_empty());
        terminal.process_input(b"\x1b]133;D;0;id=jsh-41\x07");

        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].command, "ls -la");
        assert_eq!(completed[0].id.as_deref(), Some("jsh-41"));
        assert_eq!(completed[0].agent_generation, Some(41));

        // The generation and zone were consumed by the first valid D.
        terminal.process_input(b"\x1b]133;D;0;id=jsh-41\x07");
        assert!(terminal.take_completed_commands().is_empty());
    }

    #[test]
    fn ris_releases_an_active_agent_generation_as_boundary_inferred() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        terminal
            .arm_agent_execution(51, "printf '\\ec'")
            .expect("fresh prompt is ready");
        terminal.process_input(
            b"printf '\\ec'\r\n\x1b]133;C;id=ris-51;cmdline_url=printf%20%27%5Cec%27\x07",
        );

        terminal.process_input(b"\x1bc");

        assert!(!terminal.is_command_running());
        assert!(
            terminal.command_zones.is_empty(),
            "RIS still clears history"
        );
        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].command, "printf '\\ec'");
        assert_eq!(completed[0].id.as_deref(), Some("ris-51"));
        assert_eq!(completed[0].agent_generation, Some(51));
        assert_eq!(completed[0].exit_code, None);
        assert!(!completed[0].output_available);
        assert_eq!(
            completed[0].completion_provenance,
            crate::block_mode::CompletionProvenance::BoundaryInferred
        );

        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07next\r\n\x1b]133;C\x07next");
        terminal.process_input(b"\x1b]133;D;0;id=ris-51\x07");
        assert!(terminal.is_command_running());
        assert!(terminal.take_completed_commands().is_empty());
        terminal.process_input(b"\x1b]133;D;0\x07");
        assert_eq!(terminal.take_completed_commands().len(), 1);
    }

    #[test]
    fn fresh_prompt_releases_an_agent_approval_that_never_reached_c() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A;id=armed-61\x07$ \x1b]133;B;id=armed-61\x07");
        terminal
            .arm_agent_execution(61, "echo safe")
            .expect("fresh prompt is ready");

        terminal.process_input(b"\x1b]133;A;id=next\x07$ ");

        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].command, "echo safe");
        assert_eq!(completed[0].id.as_deref(), Some("armed-61"));
        assert_eq!(completed[0].agent_generation, Some(61));
        assert_eq!(completed[0].exit_code, None);
        assert_eq!(
            completed[0].completion_provenance,
            crate::block_mode::CompletionProvenance::BoundaryInferred
        );
    }

    #[test]
    fn ris_releases_an_agent_approval_that_never_reached_c() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A;id=armed-62\x07$ \x1b]133;B;id=armed-62\x07");
        terminal
            .arm_agent_execution(62, "echo safe")
            .expect("fresh prompt is ready");

        terminal.process_input(b"\x1bc");

        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].command, "echo safe");
        assert_eq!(completed[0].id.as_deref(), Some("armed-62"));
        assert_eq!(completed[0].agent_generation, Some(62));
        assert_eq!(completed[0].exit_code, None);
        assert_eq!(
            completed[0].completion_provenance,
            crate::block_mode::CompletionProvenance::BoundaryInferred
        );
    }

    #[test]
    fn agent_suffix_collision_never_receives_the_armed_generation() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        terminal
            .arm_agent_execution(9, "ls -la")
            .expect("fresh prompt is ready");
        terminal.process_input(b"echo prefix; ls -la\r\n\x1b]133;C;id=jsh-other\x07spoof\r\n");
        terminal.process_input(b"\x1b]133;D;0;id=jsh-other\x07");

        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].command, "echo prefix; ls -la");
        assert_eq!(completed[0].agent_generation, None);
    }

    #[test]
    fn local_input_after_agent_arm_revokes_the_generation_before_echo() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        terminal
            .arm_agent_execution(9, "ls -la")
            .expect("fresh prompt is ready");
        terminal.note_user_input(b"unrelated local input");
        // Even if hostile metadata reports the originally approved text, the
        // local input boundary revoked authorization before PTY echo.
        terminal
            .process_input(b"ls -la\r\n\x1b]133;C;id=jsh-other;cmdline_url=ls%20-la\x07spoof\r\n");
        terminal.process_input(b"\x1b]133;D;0;id=jsh-other\x07");

        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].agent_generation, None);
    }

    #[test]
    fn input_after_agent_submit_taints_the_following_prompt() {
        let mut terminal = super::TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        terminal
            .arm_agent_execution(9, "ls -la")
            .expect("fresh prompt is ready");
        terminal.note_user_input(b"queued");
        terminal.process_input(b"ls -la\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07");
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");

        assert_eq!(
            terminal.agent_prompt_status(),
            super::AgentPromptStatus::InputNotEmpty
        );
        terminal.process_input(b"queued\r\n\x1b]133;A\x07");
        assert_eq!(terminal.command_zones.len(), 1);
    }

    use super::{
        history_row_layout, AgentPromptStatus, ClipboardReadKind, Color, CursorShape, HyperlinkId,
        IdleBackgroundOutput, ScrollbackLine, TerminalCell, TerminalState, ZoneOutputExport,
        MAX_COMMAND_ZONES, MAX_OSC8_ID_BYTES, MAX_OSC8_URI_BYTES, MAX_PENDING_ESCAPE,
        MAX_TERMINAL_TITLE_CHARS,
    };

    fn osc8_spans(terminal: &mut TerminalState) -> Vec<crate::link::Link> {
        let visible = terminal.get_visible_cells();
        terminal.osc8_links_in_visible_cells(visible.as_ref())
    }

    #[test]
    fn shared_engine_cells_preserve_frost_compressed_bytes() {
        let mut cell: jterm_engine::TerminalCell = TerminalCell {
            character: 'A',
            hyperlink_id: HyperlinkId::from_raw(0x1234),
            ..Default::default()
        };
        cell.flags.set_bold(true);
        cell.flags.set_blink(true);
        // Frost's retained format includes blink in extra_flags.
        let line = ScrollbackLine::compress_frost_legacy(&[cell], false);
        let jterm_engine::ScrollbackContent::Encoded(encoded) = line.content() else {
            panic!("styled row must use encoded storage");
        };
        assert_eq!(encoded, [1, b'A', 0, 0, 1, 4, 0x34, 0x12, 1]);
        assert_eq!(line.decompress(), [cell]);
        let mut streamed = Vec::new();
        line.visit_search_cells(|col, decoded| {
            streamed.push((col, decoded));
        });
        assert_eq!(streamed, [(0, cell)]);
        assert_eq!(std::mem::size_of::<TerminalCell>(), 16);
    }

    #[test]
    fn opaque_hyperlink_ids_still_require_frost_interner_and_opener() {
        let mut terminal = TerminalState::new(8, 2);
        terminal.process_batch(b"\x1b]8;;https://example.com/x\x1b\\L");
        let valid: jterm_engine::TerminalCell = terminal.vt.screen.grid[0][0];
        assert!(!valid.hyperlink_id.is_none());
        assert_eq!(
            terminal.osc8_links_in_visible_cells(&[vec![valid]]).len(),
            1
        );

        for hyperlink_id in [HyperlinkId::NONE, HyperlinkId::from_raw(u16::MAX)] {
            let forged = TerminalCell {
                hyperlink_id,
                ..valid
            };
            assert!(terminal
                .osc8_links_in_visible_cells(&[vec![forged]])
                .is_empty());
        }
        // Even a key that exists cannot bypass the host's URL-opening policy.
        terminal.osc8.apply_osc8(
            &mut terminal.vt.screen,
            ";file:///etc/passwd",
            |_| true,
            |_| false,
        );
        let rejected = TerminalCell {
            hyperlink_id: terminal.vt.screen.current_hyperlink,
            ..valid
        };
        assert!(!rejected.hyperlink_id.is_none());
        assert!(terminal
            .osc8_links_in_visible_cells(&[vec![rejected]])
            .is_empty());
    }

    #[test]
    fn osc8_marks_exact_cells_and_closes_without_marking_following_text() {
        let mut terminal = TerminalState::new(20, 3);
        terminal.process_batch(
            b"\x1b]8;id=docs;https://example.com/target\x1b\\click\x1b]8;;\x1b\\ plain",
        );

        assert_eq!(
            osc8_spans(&mut terminal),
            [crate::link::Link {
                group: None,
                location: None,
                line: 0,
                col_start: 0,
                col_end: 5,
                link_type: crate::link::LinkType::Url,
                text: "https://example.com/target".to_string(),
            }]
        );
    }

    #[test]
    fn osc8_rejects_unsafe_or_oversized_fields_before_interning() {
        let mut terminal = TerminalState::new(12, 2);
        terminal.process_batch(b"\x1b]8;;file:///etc/passwd\x1b\\unsafe");
        assert!(osc8_spans(&mut terminal).is_empty());
        assert_eq!(terminal.osc8_interned_count(), 0);

        let oversized_uri = format!(
            "\x1b]8;;https://example.com/{}\x1b\\U",
            "x".repeat(MAX_OSC8_URI_BYTES)
        );
        terminal.process_batch(oversized_uri.as_bytes());
        let oversized_id = format!(
            "\x1b]8;id={};https://example.com\x1b\\I",
            "x".repeat(MAX_OSC8_ID_BYTES + 1)
        );
        terminal.process_batch(oversized_id.as_bytes());
        assert_eq!(terminal.osc8_interned_count(), 0);
        assert!(osc8_spans(&mut terminal).is_empty());

        terminal.process_batch(
            "\x1b]8;;https://example.com/\u{202e}hidden\x1b\\Spoofed\x1b]8;;\x1b\\".as_bytes(),
        );
        terminal.process_batch(
            "\x1b]8;id=ok\u{200b};https://example.com\x1b\\Marked\x1b]8;;\x1b\\".as_bytes(),
        );
        terminal.process_batch(
            "\x1b]8;;https://example.com/\u{fffd}hidden\x1b\\Replaced\x1b]8;;\x1b\\".as_bytes(),
        );
        terminal.process_batch(
            "\x1b]8;id=ok\u{fffd};https://example.com\x1b\\Marked\x1b]8;;\x1b\\".as_bytes(),
        );
        assert_eq!(terminal.osc8_interned_count(), 0);
        assert!(osc8_spans(&mut terminal).is_empty());
    }

    #[test]
    fn osc8_survives_scrollback_and_resize_but_not_buffer_state_leaks() {
        let mut terminal = TerminalState::new(8, 2);
        terminal
            .process_batch(b"\x1b]8;;https://example.com/a\x1b\\linked\x1b]8;;\x1b\\\r\nnext\r\n");
        terminal.scroll(1);
        assert!(osc8_spans(&mut terminal)
            .iter()
            .any(|link| link.text == "https://example.com/a"));

        terminal.on_resize(10, 3);
        terminal.scroll(isize::MAX);
        assert!(osc8_spans(&mut terminal)
            .iter()
            .any(|link| link.text == "https://example.com/a"));

        terminal.scroll_to_bottom();
        terminal.process_batch(b"\x1b]8;;https://example.com/leak\x1b\\\x1b[?1049hALT");
        assert!(osc8_spans(&mut terminal).is_empty());
        terminal.process_batch(b"\x1b]8;;https://example.com/alt\x1b\\A\x1b[?1049lP");
        assert!(osc8_spans(&mut terminal)
            .iter()
            .all(|link| link.text != "https://example.com/alt"));
    }

    #[test]
    fn osc8_metadata_survives_compressed_scrollback_round_trip() {
        let mut terminal = TerminalState::new(8, 2);
        terminal
            .process_batch(b"\x1b]8;;https://example.com/x\x1b\\link\x1b]8;;\x1b\\\r\nnext\r\n");
        let restored = terminal
            .scrollback
            .front()
            .expect("linked row reached scrollback")
            .decompress();
        let links = terminal.osc8_links_in_visible_cells(&[restored]);
        assert_eq!(links.len(), 1);
        assert_eq!((links[0].col_start, links[0].col_end), (0, 4));
    }

    #[test]
    fn osc8_erase_and_ris_leave_no_clickable_metadata() {
        let mut terminal = TerminalState::new(12, 2);
        terminal.process_batch(b"\x1b]8;;https://example.com/x\x1b\\linked");
        assert_eq!(osc8_spans(&mut terminal).len(), 1);

        terminal.process_batch(b"\r\x1b[2K");
        assert!(osc8_spans(&mut terminal).is_empty());
        terminal.process_batch(b"\x1b]8;;https://example.com/y\x1b\\again\x1bc");
        assert_eq!(terminal.osc8_interned_count(), 0);
        assert!(osc8_spans(&mut terminal).is_empty());
    }

    #[test]
    fn scrollback_compression_round_trips_blink_style() {
        let mut cells = vec![TerminalCell::default(); 4];
        cells[0].character = 'A';
        cells[0].foreground = Color::BrightCyan;
        cells[0].flags.set_blink(true);
        cells[1] = cells[0];
        cells[2].character = 'B';
        cells[2].flags.set_strikethrough(true);

        let restored = ScrollbackLine::compress_frost_legacy(&cells, false).decompress();

        assert_eq!(restored.len(), cells.len());
        for (column, (actual, expected)) in restored.iter().zip(&cells).enumerate() {
            assert_eq!(
                actual.character, expected.character,
                "character differs at column {column}"
            );
            assert_eq!(
                actual.foreground, expected.foreground,
                "foreground differs at column {column}"
            );
            assert_eq!(
                actual.background, expected.background,
                "background differs at column {column}"
            );
            assert_eq!(
                actual.flags, expected.flags,
                "flags differ at column {column}"
            );
        }
    }

    #[test]
    fn compressed_row_layout_is_exact_without_decompressing_cells() {
        let mut encoded_cells = vec![TerminalCell::default(); 8];
        encoded_cells[0].character = 'A';
        // A styled space is retained by compression and must contribute to
        // layout even though its glyph is visually blank.
        encoded_cells[2].foreground = Color::Red;
        encoded_cells[4].character = '中';
        encoded_cells[4].flags.set_wide(true);
        encoded_cells[5].flags.set_wide_continuation(true);
        let encoded = ScrollbackLine::compress_frost_legacy(&encoded_cells, true);

        super::PROJECTED_HISTORY_DECOMPRESS_COUNT.with(|count| count.set(0));
        let layout = history_row_layout(&encoded, 17);
        assert_eq!(layout.absolute_row, 17);
        assert_eq!(layout.raw_row, encoded.raw_row_id());
        assert_eq!(layout.active_len, 6);
        assert_eq!(layout.wide_continuations.as_slice(), &[5]);
        assert!(layout.wrapped);
        assert_eq!(
            super::PROJECTED_HISTORY_DECOMPRESS_COUNT.with(|count| count.get()),
            0,
            "layout planning must not materialize terminal cells"
        );

        let mut plain_cells = vec![TerminalCell::default(); 8];
        plain_cells[0].character = 'A';
        plain_cells[1].character = 'B';
        let plain = history_row_layout(
            &ScrollbackLine::compress_frost_legacy(&plain_cells, false),
            3,
        );
        assert_eq!(plain.active_len, 2);
        assert!(plain.wide_continuations.is_empty());
        assert!(!plain.wrapped);

        let mut styled_blank = vec![TerminalCell::default(); 8];
        styled_blank[3].foreground = Color::Red;
        let styled_blank = history_row_layout(
            &ScrollbackLine::compress_frost_legacy(&styled_blank, false),
            4,
        );
        assert_eq!(
            styled_blank.active_len, 0,
            "P0 history reflow strips a trailing foreground-styled blank"
        );

        let mut decorated_blank = vec![TerminalCell::default(); 8];
        decorated_blank[3].flags.set_bold(true);
        let decorated_blank = history_row_layout(
            &ScrollbackLine::compress_frost_legacy(&decorated_blank, false),
            5,
        );
        assert_eq!(
            decorated_blank.active_len, 0,
            "P0 history reflow strips a trailing style-only blank"
        );

        let mut background_blank = vec![TerminalCell::default(); 8];
        background_blank[3].background = Color::Blue;
        let background_blank = history_row_layout(
            &ScrollbackLine::compress_frost_legacy(&background_blank, false),
            6,
        );
        assert_eq!(
            background_blank.active_len, 4,
            "P0 history reflow retains a trailing background-painted blank"
        );
    }

    #[test]
    fn identity_projection_plan_matches_eager_history_reflow_across_widths() {
        for cols in 1..=9 {
            let mut terminal = TerminalState::new(cols, 3);
            let mut first = vec![TerminalCell::default(); 7];
            first[0].character = 'A';
            first[1].character = '中';
            first[1].flags.set_wide(true);
            first[2].flags.set_wide_continuation(true);
            first[4].foreground = Color::Red;
            let mut second = vec![TerminalCell::default(); 7];
            second[0].character = 'B';
            second[1].character = 'C';
            let history = vec![
                ScrollbackLine::compress_frost_legacy(&first, true),
                ScrollbackLine::compress_frost_legacy(&second, false),
                ScrollbackLine::compress_frost_legacy(&[TerminalCell::default(); 7], false),
            ];
            for line in &history {
                terminal.push_scrollback_compressed(line.clone());
            }

            let plan = terminal.identity_projection_plan(cols);
            let eager = TerminalState::reflow_projected_origins(&history, cols, 0);
            assert_eq!(
                plan.rows.len(),
                eager.len() + terminal.vt.screen.grid.rows(),
                "width {cols}"
            );
            for (planned, eager) in plan.rows.iter().zip(&eager) {
                let mut expected: Vec<_> = eager
                    .spans
                    .iter()
                    .map(|span| super::RawSlice {
                        view_col_start: span.view_col_start,
                        source: super::RawSliceSource {
                            absolute_row: span.raw_absolute_row,
                            col_start: span.raw_col_start,
                        },
                        origin: Some(super::RawSliceOrigin {
                            row: span.raw_row,
                            col_start: span.raw_col_start,
                        }),
                        len: span.view_col_end - span.view_col_start,
                        narrow_wide_body: false,
                    })
                    .collect();
                if cols == 1 {
                    for slice in &mut expected {
                        let line = &history[slice.source.absolute_row];
                        slice.narrow_wide_body =
                            history_row_layout(line, slice.source.absolute_row)
                                .wide_continuations
                                .binary_search(&(slice.source.col_start + 1))
                                .is_ok();
                    }
                }
                assert_eq!(planned.raw_slices.as_slice(), expected, "width {cols}");
                assert_eq!(planned.row_source, eager.row_source, "width {cols}");
            }
        }
    }

    #[test]
    fn identity_projection_plan_trailing_blank_rules_match_eager_p0() {
        let mut foreground = vec![TerminalCell::default(); 8];
        foreground[3].foreground = Color::Red;
        let mut style = vec![TerminalCell::default(); 8];
        style[3].flags.set_bold(true);
        let mut background = vec![TerminalCell::default(); 8];
        background[3].background = Color::Blue;
        let history = vec![
            ScrollbackLine::compress_frost_legacy(&foreground, false),
            ScrollbackLine::compress_frost_legacy(&style, false),
            ScrollbackLine::compress_frost_legacy(&background, false),
        ];

        let plan = super::ProjectionPlan::identity(
            history
                .iter()
                .enumerate()
                .map(|(row, line)| history_row_layout(line, row)),
            std::iter::empty(),
            2,
        );
        let eager = TerminalState::reflow_projected_origins(&history, 2, 0);
        assert_eq!(plan.rows.len(), eager.len());
        for (planned, eager) in plan.rows.iter().zip(&eager) {
            assert_eq!(planned.raw_slices.len(), eager.spans.len());
            for (slice, span) in planned.raw_slices.iter().zip(&eager.spans) {
                assert_eq!(slice.view_col_start, span.view_col_start);
                assert_eq!(slice.origin.map(|origin| origin.row), Some(span.raw_row));
                assert_eq!(slice.source.absolute_row, span.raw_absolute_row);
                assert_eq!(slice.source.col_start, span.raw_col_start);
                assert_eq!(slice.len, span.view_col_end - span.view_col_start);
            }
        }
        assert!(plan.rows[0].raw_slices.is_empty());
        assert!(plan.rows[1].raw_slices.is_empty());
        assert_eq!(plan.rows[2].raw_slices[0].len, 2);
        assert_eq!(plan.rows[3].raw_slices[0].source.col_start, 2);
    }

    #[test]
    fn identity_projection_plan_keeps_history_grid_boundary_and_wide_narrowing() {
        let mut terminal = TerminalState::new(1, 2);
        let mut wide = vec![TerminalCell::default(); 3];
        wide[0].character = '中';
        wide[0].flags.set_wide(true);
        wide[1].flags.set_wide_continuation(true);
        terminal.push_scrollback_compressed(ScrollbackLine::compress_frost_legacy(&wide, true));
        terminal.vt.screen.grid.get_mut(0, 0).character = 'G';
        terminal.vt.screen.grid.row_wrapped[0] = true;

        let plan = terminal.identity_projection_plan(1);
        assert_eq!(
            plan.rows.len(),
            3,
            "one history glyph row plus two grid rows"
        );
        assert!(plan.rows[0].raw_slices[0].narrow_wide_body);
        assert_eq!(
            plan.rows[1].row_source,
            Some(super::RowSource {
                raw_row: terminal.vt.screen.grid.row_ids()[0],
                raw_absolute_row: 1,
            })
        );
        assert_eq!(plan.rows[1].raw_slices[0].source.col_start, 0);
        assert!(
            plan.rows[1].wrapped,
            "grid wrapping is metadata, not a join"
        );
    }

    #[test]
    fn identity_projection_plan_untracked_sources_keep_bytes_but_origins_fail_closed() {
        let mut terminal = TerminalState::new(6, 2);
        terminal.vt.screen.grid.get_mut(0, 0).character = 'x';
        terminal.vt.screen.grid.get_mut(1, 0).character = 'g';
        terminal.vt.screen.grid.row_ids_mut()[1] = super::RawRowId::UNTRACKED;
        let mut history_cells = vec![TerminalCell::default(); 6];
        history_cells[0].character = 'h';
        history_cells[1].foreground = Color::Red;
        terminal.push_scrollback_compressed(ScrollbackLine::compress_preserving_blink(
            &history_cells,
            false,
        ));

        let plan = terminal.identity_projection_plan(6);
        assert_eq!(plan.rows.len(), 3);
        assert_eq!(plan.rows[0].raw_slices.len(), 1);
        assert_eq!(plan.rows[0].raw_slices[0].view_col_start, 0);
        assert_eq!(plan.rows[0].raw_slices[0].source.col_start, 0);
        assert_eq!(plan.rows[0].raw_slices[0].origin, None);
        assert_eq!(plan.rows[0].row_source, None);
        assert_eq!(plan.rows[1].raw_slices[0].len, 6);
        assert_eq!(
            plan.rows[1].row_source,
            Some(super::RowSource {
                raw_row: terminal.vt.screen.grid.row_ids()[0],
                raw_absolute_row: 1,
            })
        );
        assert_eq!(plan.rows[2].raw_slices.len(), 1);
        assert_eq!(plan.rows[2].raw_slices[0].origin, None);
        assert_eq!(plan.rows[2].row_source, None);

        let actual = terminal.materialize_identity_projection_plan(&plan);
        let history: Vec<_> = terminal.scrollback.iter().cloned().collect();
        let mut expected = TerminalState::reflow_projected_origins(&history, 6, 0)
            .into_iter()
            .map(|line| line.cells)
            .collect::<Vec<_>>();
        expected.extend(terminal.vt.screen.grid.to_vec());
        assert_eq!(actual, expected, "UNTRACKED affects origins, never cells");
    }

    #[test]
    fn identity_projection_plan_is_layout_only_and_linear_for_deep_history() {
        let mut terminal = TerminalState::new(80, 2);
        terminal.set_max_scrollback(10_001);
        let mut cells = vec![TerminalCell::default(); 80];
        cells[0].character = 'x';
        cells[0].foreground = Color::Red;
        for _ in 0..10_000 {
            terminal
                .push_scrollback_compressed(ScrollbackLine::compress_frost_legacy(&cells, false));
        }
        assert!(terminal
            .scrollback
            .iter()
            .all(|line| matches!(line.content(), jterm_engine::ScrollbackContent::Encoded(_))));

        super::PROJECTED_HISTORY_DECOMPRESS_COUNT.with(|count| count.set(0));
        super::PROJECTED_HISTORY_LAYOUT_BYTE_SCAN_COUNT.with(|count| count.set(0));
        let plan = terminal.identity_projection_plan(80);
        assert_eq!(
            super::PROJECTED_HISTORY_DECOMPRESS_COUNT.with(|count| count.get()),
            0,
            "full-document planning must not materialize scrollback cells"
        );
        assert_eq!(
            super::PROJECTED_HISTORY_LAYOUT_BYTE_SCAN_COUNT.with(|count| count.get()),
            0,
            "cached layout planning must not scan encoded cell records"
        );
        assert_eq!(plan.rows.len(), 10_000 + terminal.vt.screen.grid.rows());
        assert!(plan.raw_slice_count <= plan.rows.len());
        assert_eq!(
            plan.metadata_units(),
            plan.rows.len() + plan.raw_rows.len() + plan.raw_slice_count
        );
        assert!(plan.metadata_units() <= 3 * plan.rows.len());
    }

    #[test]
    fn identity_projection_matches_live_cells_and_round_trips_every_cell() {
        let mut terminal = TerminalState::new(6, 3);
        terminal.process_batch("A中Z".as_bytes());
        let expected = terminal.get_visible_cells();
        let row_ids: Vec<_> = (0..terminal.vt.screen.grid.rows())
            .map(|row| {
                terminal
                    .vt
                    .screen
                    .grid
                    .raw_row_id(row)
                    .expect("retained row id")
            })
            .collect();

        let projection = terminal.get_projected_viewport(true);
        assert!(projection.is_identity());
        assert!(projection.uses_identity_fast_path());
        assert_eq!(projection.cells(), expected.as_ref());
        assert_eq!(
            projection.row_wrapped(),
            terminal.vt.screen.grid.row_wrapped.as_slice()
        );
        assert!(std::sync::Arc::ptr_eq(&expected, &projection.cells));

        for (row, row_id) in row_ids.into_iter().enumerate() {
            for col in 0..terminal.vt.screen.grid.cols() {
                let view = super::ViewportCell { row, col };
                let origin = projection.view_to_raw(view).expect("live raw origin");
                assert_eq!(origin, super::RawCellOrigin { row: row_id, col });
                assert_eq!(projection.raw_to_view(origin), Some(view));
            }
        }

        let wide_body = projection
            .view_to_raw(super::ViewportCell { row: 0, col: 1 })
            .expect("wide body origin");
        let continuation = projection
            .view_to_raw(super::ViewportCell { row: 0, col: 2 })
            .expect("wide continuation origin");
        assert_eq!(wide_body.row, continuation.row);
        assert_eq!(continuation.col, wide_body.col + 1);
        assert_ne!(wide_body, continuation);

        let cached = terminal.get_projected_viewport(true);
        assert!(std::sync::Arc::ptr_eq(&projection, &cached));
        assert_eq!(projection.view_revision(), cached.view_revision());
    }

    #[test]
    fn finished_output_range_keeps_same_row_prompt_suffix_outside() {
        let mut terminal = TerminalState::new(20, 4);
        terminal.process_input(
            "\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07中Z\x1b]133;D;0\x07".as_bytes(),
        );
        let zone_id = terminal.command_zones.back().expect("finished zone").id;
        let row_id = terminal
            .vt
            .screen
            .grid
            .raw_row_id(0)
            .expect("tracked output row");
        let before_suffix = terminal
            .finished_output_range(zone_id)
            .expect("exact finished output");
        assert_eq!(
            before_suffix.start,
            super::RawCellBoundary {
                row: row_id,
                col: 5
            }
        );
        assert_eq!(
            before_suffix.end,
            super::RawCellBoundary {
                row: row_id,
                col: 8
            }
        );

        terminal.process_input("界$ next".as_bytes());
        assert_eq!(terminal.finished_output_range(zone_id), Some(before_suffix));
    }

    #[test]
    fn finished_output_range_rejects_cursor_back_but_accepts_pending_wrap() {
        let mut cursor_back = TerminalState::new(8, 4);
        cursor_back.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07x\r\n\x1b]133;C\x07abc\r\x1b]133;D;0\x07",
        );
        let id = cursor_back.command_zones.back().expect("finished zone").id;
        assert_eq!(cursor_back.finished_output_range(id), None);

        let mut wrapped = TerminalState::new(8, 4);
        wrapped.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07x\r\n\x1b]133;C\x0712345678\x1b]133;D;0\x07",
        );
        let id = wrapped.command_zones.back().expect("finished zone").id;
        let range = wrapped
            .finished_output_range(id)
            .expect("pending-wrap range");
        assert_eq!(range.end.col, 8);
    }

    #[test]
    fn finished_output_range_includes_trailing_blank_rows_before_marker() {
        let mut terminal = TerminalState::new(12, 5);
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07x\r\n\x1b]133;C\x07out\r\n\r\n\x1b]133;D;0\x07",
        );
        let zone = terminal.command_zones.back().expect("finished zone");
        assert_eq!(zone.output_start, Some(1));
        assert_eq!(zone.output_end, Some(3));
        let range = terminal
            .finished_output_range(zone.id)
            .expect("blank rows retain exact provenance");
        assert_eq!(
            range.end.row,
            terminal
                .vt
                .screen
                .grid
                .raw_row_id(2)
                .expect("last blank output row")
        );
        assert_eq!(range.end.col, 12);
        assert_eq!(
            terminal.finished_output_provenance[&zone.id].row_ids.len(),
            2
        );
    }

    #[test]
    fn finished_output_range_expands_wide_boundaries_and_rejects_replacement() {
        let mut terminal = TerminalState::new(8, 3);
        terminal.vt.screen.grid[0][2].character = '中';
        terminal.vt.screen.grid[0][2].flags.set_wide(true);
        terminal.vt.screen.grid[0][3]
            .flags
            .set_wide_continuation(true);
        let provenance = terminal
            .bind_finished_output_provenance(0, 3, 0, 3)
            .expect("wide boundaries become nonempty");
        assert_eq!(provenance.range.start.col, 2);
        assert_eq!(provenance.range.end.col, 4);
        let lead_end = terminal
            .bind_finished_output_provenance(0, 0, 0, 2)
            .expect("wide lead is an exact boundary before the glyph");
        assert_eq!(lead_end.range.end.col, 2);

        terminal.process_input(
            b"\r\x1b]133;A\x07$ \x1b]133;B\x07x\r\n\x1b]133;C\x07out\x1b]133;D;0\x07",
        );
        let zone_id = terminal.command_zones.back().expect("finished zone").id;
        let range = terminal
            .finished_output_range(zone_id)
            .expect("bound provenance");
        let row = terminal
            .vt
            .screen
            .grid
            .row_ids()
            .iter()
            .position(|row| *row == range.start.row)
            .expect("range row retained");
        terminal.vt.screen.grid.row_ids_mut()[row] = super::RawRowId::allocate_process_unique();
        assert_eq!(terminal.finished_output_range(zone_id), None);
    }

    #[test]
    fn collapse_plan_splices_same_row_prefix_summary_and_suffix_without_mutating_raw() {
        let mut terminal = TerminalState::new(20, 4);
        terminal.process_input(
            "\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07中Z\x1b]133;D;0\x07界$ next".as_bytes(),
        );
        let zone_id = terminal.command_zones.back().expect("finished zone").id;
        let raw_before = terminal.vt.screen.grid.to_vec();
        let identity = terminal.identity_projection_plan(20);
        let mut policy = super::ProjectionPolicy::new();
        assert!(policy.collapse(zone_id));
        let collapsed = terminal.collapsed_projection_plan(20, &policy);

        assert_eq!(
            terminal.vt.screen.grid.to_vec(),
            raw_before,
            "projection is read-only"
        );
        assert_eq!(
            collapsed.effective_collapsed,
            std::collections::BTreeSet::from([zone_id])
        );
        assert_eq!(collapsed.rows.len(), identity.rows.len() + 2);
        assert_eq!(collapsed.rows[0].raw_slices[0].source.col_start, 0);
        assert_eq!(collapsed.rows[0].raw_slices[0].len, 5);
        assert!(matches!(
            collapsed.rows[1].kind,
            super::ProjectedRowKind::CollapsedSummary {
                key: super::SyntheticRowKey { zone_id: id, .. },
                hidden_display_rows: 1,
                ..
            } if id == zone_id
        ));
        assert!(collapsed.rows[1].raw_slices.is_empty());
        assert_eq!(collapsed.rows[2].raw_slices[0].view_col_start, 8);
        assert_eq!(collapsed.rows[2].raw_slices[0].source.col_start, 8);
        assert_eq!(
            collapsed.rows[2].raw_slices[0].len, 12,
            "the post-output prompt suffix keeps its original columns"
        );
        let materialized = terminal.materialize_identity_projection_plan(&collapsed);
        assert_eq!(materialized[0][0].character, '$');
        assert!(materialized[1]
            .iter()
            .all(|cell| *cell == TerminalCell::default()));
        assert_eq!(materialized[2][8].character, '界');
        assert_eq!(materialized[2][10].character, '$');
    }

    #[test]
    fn collapse_plan_hides_multiple_rows_and_counts_blank_output_row() {
        let mut terminal = TerminalState::new(12, 5);
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07x\r\n\x1b]133;C\x07out\r\n\r\n\x1b]133;D;0\x07tail",
        );
        let zone_id = terminal.command_zones.back().expect("finished zone").id;
        let mut policy = super::ProjectionPolicy::new();
        assert!(policy.collapse(zone_id));
        let collapsed = terminal.collapsed_projection_plan(12, &policy);
        let summary = collapsed
            .rows
            .iter()
            .find_map(|row| match row.kind {
                super::ProjectedRowKind::CollapsedSummary {
                    hidden_display_rows,
                    ..
                } => Some(hidden_display_rows),
                super::ProjectedRowKind::Raw
                | super::ProjectedRowKind::Padding
                | super::ProjectedRowKind::BlockSpacer { .. }
                | super::ProjectedRowKind::BlockChrome { .. } => None,
            })
            .expect("one summary row");
        assert_eq!(summary, 2, "visible output plus its blank line are hidden");
        assert_eq!(
            collapsed
                .rows
                .iter()
                .filter(|row| matches!(row.kind, super::ProjectedRowKind::CollapsedSummary { .. }))
                .count(),
            1
        );
        let visible = terminal.materialize_identity_projection_plan(&collapsed);
        assert!(visible.iter().flatten().any(|cell| cell.character == 't'));
        assert!(!visible.iter().flatten().any(|cell| cell.character == 'o'));
    }

    #[test]
    fn collapse_plan_keeps_two_disjoint_ranges_on_one_raw_row() {
        let mut terminal = TerminalState::new(12, 2);
        terminal.process_input(b"abcdefghijkl");
        let raw_row = terminal
            .vt
            .screen
            .grid
            .raw_row_id(0)
            .expect("tracked grid row");
        let base = terminal.identity_projection_plan(12);
        let collapses = [
            super::ResolvedCollapse {
                range: super::FinishedOutputRange {
                    zone_id: 41,
                    start: super::RawCellBoundary {
                        row: raw_row,
                        col: 2,
                    },
                    end: super::RawCellBoundary {
                        row: raw_row,
                        col: 4,
                    },
                },
                start_absolute: 0,
                end_absolute: 0,
            },
            super::ResolvedCollapse {
                range: super::FinishedOutputRange {
                    zone_id: 42,
                    start: super::RawCellBoundary {
                        row: raw_row,
                        col: 6,
                    },
                    end: super::RawCellBoundary {
                        row: raw_row,
                        col: 8,
                    },
                },
                start_absolute: 0,
                end_absolute: 0,
            },
        ];
        let collapsed = base.splice_collapses(&collapses, 9);
        assert_eq!(
            collapsed.effective_collapsed,
            std::collections::BTreeSet::from([41, 42])
        );
        assert_eq!(
            collapsed
                .rows
                .iter()
                .filter(|row| matches!(row.kind, super::ProjectedRowKind::CollapsedSummary { .. }))
                .count(),
            2
        );
        let visible = terminal.materialize_identity_projection_plan(&collapsed);
        let text: String = visible
            .iter()
            .flat_map(|row| row.iter().map(|cell| cell.character))
            .collect();
        assert!(text.contains("ab"));
        assert!(text.contains("ef"));
        assert!(text.contains("ijkl"));
        assert!(!text.contains('c'));
        assert!(!text.contains('g'));
    }

    #[test]
    fn has_prompt_marks_separates_no_shell_integration_from_no_prompt_that_way() {
        // A shell that never emits OSC 133: prompt navigation refuses, and the
        // pane must be able to say the refusal is about shell integration.
        let mut plain = TerminalState::new(20, 4);
        plain.process_input(b"$ ls\r\nfile\r\n");
        assert!(!plain.has_prompt_marks());
        assert!(!plain.jump_to_prev_prompt());

        // With marks present the same refusal means "no prompt that way",
        // which is a different message.
        let mut marked = TerminalState::new(20, 4);
        marked.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07one\x1b]133;C\x07out\r\n\x1b]133;D;0\x07",
        );
        assert!(marked.has_prompt_marks());
        // Already at the live view, so there is no earlier prompt above it.
        assert!(!marked.jump_to_next_prompt());

        // Marks survive their rows being trimmed only while a zone keeps live
        // rows; an all-evicted pane reports no marks rather than pretending.
        marked.set_max_scrollback(1);
        for _ in 0..64 {
            marked.process_input(b"filler\r\n");
        }
        assert!(marked.command_zones.iter().all(|zone| zone.rows_evicted));
        assert!(!marked.has_prompt_marks());
    }

    #[test]
    fn provenance_orphan_scan_runs_only_on_trims_that_evict_a_zone() {
        // Two finished zones with captured-output provenance, then a small
        // scrollback cap so every further line trims exactly one row.
        let mut terminal = TerminalState::new(20, 2);
        terminal.set_max_scrollback(8);
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07one\x1b]133;C\x07out1\r\n\x1b]133;D;0\x07",
        );
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07two\x1b]133;C\x07out2\r\n\x1b]133;D;0\x07",
        );
        let zones: Vec<u64> = terminal.command_zones.iter().map(|zone| zone.id).collect();
        assert_eq!(zones.len(), 2);
        assert_eq!(terminal.finished_output_provenance.len(), 2);

        // Fill scrollback to the cap without evicting either zone's rows.
        while terminal.scrollback.len() < 8 {
            terminal.process_input(b"filler\r\n");
        }
        assert!(terminal.command_zones.iter().all(|zone| !zone.rows_evicted));

        // Steady state: every line now trims a row. Until a trim reaches a
        // zone's prompt row the rescan must not run at all.
        super::PROVENANCE_ORPHAN_SCAN_COUNT.with(|count| count.set(0));
        let evicted_before = terminal
            .command_zones
            .iter()
            .filter(|zone| zone.rows_evicted)
            .count();
        terminal.process_input(b"filler\r\n");
        let evicted_after = terminal
            .command_zones
            .iter()
            .filter(|zone| zone.rows_evicted)
            .count();
        let scans = super::PROVENANCE_ORPHAN_SCAN_COUNT.with(|count| count.get());
        assert_eq!(scans, usize::from(evicted_after > evicted_before));

        // Trim until both zones lose their rows; provenance is still dropped.
        for _ in 0..32 {
            terminal.process_input(b"filler\r\n");
        }
        assert!(terminal.command_zones.iter().all(|zone| zone.rows_evicted));
        assert!(terminal.finished_output_provenance.is_empty());
        assert!(super::PROVENANCE_ORPHAN_SCAN_COUNT.with(|count| count.get()) > 0);
    }

    /// Past the scrollback cap every scrolled line trims a row, and rebasing
    /// the retained zones for it used to be a per-line walk of the whole
    /// 256-entry deque on the PTY ingest path. The shift is uniform, so it is
    /// accumulated and applied once per batch — and the anchors a reader sees
    /// afterwards must be exactly what the per-line walk produced.
    #[test]
    fn zone_rebase_is_amortised_per_batch_and_lands_on_the_same_anchors() {
        let seed = |terminal: &mut TerminalState| {
            terminal.set_max_scrollback(64);
            for index in 0..4 {
                terminal.process_input(
                    format!(
                        "\x1b]133;A\x07$ \x1b]133;B\x07cmd{index}\x1b]133;C\x07out{index}\r\n\x1b]133;D;0\x07"
                    )
                    .as_bytes(),
                );
            }
        };
        let anchors = |terminal: &TerminalState| -> Vec<_> {
            terminal
                .command_zones
                .iter()
                .map(|zone| {
                    (
                        zone.id,
                        zone.prompt_start,
                        zone.command_start,
                        zone.output_start,
                        zone.output_end,
                        zone.rows_evicted,
                    )
                })
                .collect()
        };

        // One batch that scrolls far past the cap.
        let mut batched = TerminalState::new(20, 2);
        seed(&mut batched);
        let filler = "filler\r\n".repeat(200);
        super::ZONE_REBASE_SCAN_COUNT.with(|scans| scans.set(0));
        batched.process_input(filler.as_bytes());
        let batched_scans = super::ZONE_REBASE_SCAN_COUNT.with(|scans| scans.get());

        // The same 200 lines fed one at a time: 200 batches, so 200 rebases.
        let mut per_line = TerminalState::new(20, 2);
        seed(&mut per_line);
        super::ZONE_REBASE_SCAN_COUNT.with(|scans| scans.set(0));
        for _ in 0..200 {
            per_line.process_input(b"filler\r\n");
        }
        let per_line_scans = super::ZONE_REBASE_SCAN_COUNT.with(|scans| scans.get());

        assert_eq!(
            anchors(&batched),
            anchors(&per_line),
            "the accumulated rebase must land exactly where the per-row one did"
        );
        assert_eq!(
            batched_scans, 1,
            "one ingest batch rebases the zone deque once, however many rows it trimmed"
        );
        assert!(
            per_line_scans > batched_scans,
            "the per-batch bound is what makes this amortised"
        );

        // A trim is never observable unsettled: the batch above ended with
        // nothing outstanding, and so does an explicit cap change.
        assert_eq!(batched.pending_zone_row_trim, 0);
        batched.set_max_scrollback(4);
        assert_eq!(batched.pending_zone_row_trim, 0);

        // A zone recorded mid-batch joins the retained ones in the settled
        // space, so its anchors stay consistent with theirs.
        let mut mid_batch = TerminalState::new(20, 2);
        seed(&mut mid_batch);
        let mut stream = "filler\r\n".repeat(100);
        stream.push_str("\x1b]133;A\x07$ \x1b]133;B\x07late\x1b]133;C\x07out\r\n\x1b]133;D;0\x07");
        mid_batch.process_input(stream.as_bytes());
        let live: Vec<_> = mid_batch
            .command_zones
            .iter()
            .filter(|zone| !zone.rows_evicted)
            .map(|zone| zone.prompt_start)
            .collect();
        assert!(
            live.windows(2).all(|pair| pair[0] < pair[1]),
            "retained prompts stay strictly ordered: {live:?}"
        );
        assert!(live
            .iter()
            .all(|&row| row < mid_batch.scrollback.len() + mid_batch.vt.screen.grid.rows()));

        // `on_resize` is the one trimming entry point reached from the window
        // manager rather than from the ingest path, so it has to settle on its
        // own. A row shrink pushes on-screen rows into a full scrollback, which
        // evicts from the front and accumulates a rebase; leaving it pending
        // would hand every reader of `command_zones` anchors pointing at rows
        // that have already moved.
        // Scrollback must already be at its cap, and the zones must still be
        // live, or a resize push evicts nothing and the fixture proves nothing.
        let mut resized = TerminalState::new(20, 8);
        resized.set_max_scrollback(16);
        resized.process_input("filler\r\n".repeat(40).as_bytes());
        for index in 0..4 {
            resized.process_input(
                format!(
                    "\x1b]133;A\x07$ \x1b]133;B\x07cmd{index}\x1b]133;C\x07out{index}\r\n\x1b]133;D;0\x07"
                )
                .as_bytes(),
            );
        }
        assert_eq!(resized.scrollback.len(), 16, "the cap must be reached");
        assert!(
            resized.command_zones.iter().any(|zone| !zone.rows_evicted),
            "the fixture must retain a live zone to rebase"
        );
        assert_eq!(resized.pending_zone_row_trim, 0);
        let before = anchors(&resized);
        for row in 0..6 {
            resized.vt.screen.cursor_row = resized.vt.screen.grid.rows().saturating_sub(1);
            resized.on_resize(20, 7 - row);
            assert_eq!(
                resized.pending_zone_row_trim, 0,
                "a resize must not leave an unsettled rebase"
            );
        }
        let after = anchors(&resized);
        assert_ne!(
            before, after,
            "the fixture must really trim, or it proves nothing"
        );
        let live_after: Vec<_> = resized
            .command_zones
            .iter()
            .filter(|zone| !zone.rows_evicted)
            .map(|zone| zone.prompt_start)
            .collect();
        assert!(
            live_after
                .iter()
                .all(|&row| row < resized.scrollback.len() + resized.vt.screen.grid.rows()),
            "every retained anchor stays inside the buffer: {live_after:?}"
        );
    }

    #[test]
    fn collapse_policy_prunes_stale_and_overlapping_ranges_as_a_component() {
        let mut terminal = TerminalState::new(20, 4);
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07output\x1b]133;D;0\x07",
        );
        let first = terminal
            .command_zones
            .back()
            .expect("finished zone")
            .clone();
        let first_provenance = terminal.finished_output_provenance[&first.id].clone();
        let second_id = first.id + 10_000;
        let mut second = first.clone();
        second.id = second_id;
        let mut second_provenance = first_provenance;
        second_provenance.range.zone_id = second_id;
        terminal.command_zones.push_back(second);
        terminal
            .finished_output_provenance
            .insert(second_id, second_provenance);

        let mut policy = super::ProjectionPolicy::new();
        assert!(policy.collapse(first.id));
        assert!(policy.collapse(second_id));
        assert!(policy.collapse(u64::MAX));
        assert!(terminal.resolved_collapses(&policy).is_empty());
        let plan = terminal.collapsed_projection_plan(20, &policy);
        assert!(plan.effective_collapsed.is_empty());
        assert!(plan
            .rows
            .iter()
            .all(|row| matches!(row.kind, super::ProjectedRowKind::Raw)));
    }

    #[test]
    fn collapse_plan_is_layout_only_and_metadata_linear_for_deep_history() {
        let mut terminal = TerminalState::new(80, 2);
        terminal.set_max_scrollback(10_001);
        let mut cells = vec![TerminalCell::default(); 80];
        cells[0].character = 'x';
        cells[0].foreground = Color::Red;
        for _ in 0..10_000 {
            terminal
                .push_scrollback_compressed(ScrollbackLine::compress_frost_legacy(&cells, false));
        }
        let identity = terminal.identity_projection_plan(80);
        let collapses: Vec<_> = (0..128)
            .map(|index| {
                let absolute = index * 64;
                let row = terminal.scrollback[absolute].raw_row_id();
                super::ResolvedCollapse {
                    range: super::FinishedOutputRange {
                        zone_id: index as u64,
                        start: super::RawCellBoundary { row, col: 0 },
                        end: super::RawCellBoundary { row, col: 1 },
                    },
                    start_absolute: absolute,
                    end_absolute: absolute,
                }
            })
            .collect();
        super::PROJECTED_HISTORY_DECOMPRESS_COUNT.with(|count| count.set(0));
        let base_units = identity.metadata_units();
        let collapsed = identity.splice_collapses(&collapses, 2);
        assert_eq!(
            super::PROJECTED_HISTORY_DECOMPRESS_COUNT.with(|count| count.get()),
            0
        );
        assert_eq!(collapsed.effective_collapsed.len(), collapses.len());
        assert!(collapsed.metadata_units() <= base_units + 4 * collapses.len());
        assert!(collapsed.rows.len() <= 10_002 + 2 * collapses.len());
    }

    #[test]
    fn projected_viewport_identity_and_stale_policies_share_the_p0_arc() {
        let mut terminal = TerminalState::new(12, 4);
        terminal.process_input(b"plain");
        let identity = super::ProjectionPolicy::new();
        let base = terminal.get_projected_viewport(true);
        let same = terminal.get_projected_viewport_with_policy(true, &identity, 0);
        assert!(std::sync::Arc::ptr_eq(&base, &same));
        assert!(std::sync::Arc::ptr_eq(&base.cells, &same.cells));

        let mut stale = super::ProjectionPolicy::new();
        assert!(stale.collapse(u64::MAX));
        let stale_view = terminal.get_projected_viewport_with_policy(true, &stale, 0);
        assert!(std::sync::Arc::ptr_eq(&base, &stale_view));

        let bypass = terminal.get_projected_viewport(false);
        let bypass_policy = terminal.get_projected_viewport_with_policy(false, &stale, 99);
        assert!(std::sync::Arc::ptr_eq(&bypass, &bypass_policy));
        assert_eq!(bypass_policy.mode(), super::ProjectionMode::Bypass);
    }

    #[test]
    fn deep_stale_collapse_policy_does_not_build_a_projection_plan() {
        let mut terminal = TerminalState::new(80, 4);
        terminal.set_max_scrollback(10_001);
        let mut cells = vec![TerminalCell::default(); 80];
        cells[0].character = 'x';
        for _ in 0..10_000 {
            terminal
                .push_scrollback_compressed(ScrollbackLine::compress_frost_legacy(&cells, false));
        }
        let base = terminal.get_projected_viewport(true);
        let mut stale = super::ProjectionPolicy::new();
        assert!(stale.collapse(u64::MAX));
        super::PROJECTION_PLAN_BUILD_COUNT.with(|count| count.set(0));

        let projected = terminal.get_projected_viewport_with_policy(true, &stale, 0);

        assert!(std::sync::Arc::ptr_eq(&base, &projected));
        assert_eq!(
            super::PROJECTION_PLAN_BUILD_COUNT.with(|count| count.get()),
            0
        );
    }

    #[test]
    fn collapse_with_no_projected_cell_intersection_shares_the_identity_arc() {
        let mut terminal = TerminalState::new(20, 2);
        terminal
            .process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07   \x1b]133;D;0\x07");
        let zone_id = terminal.command_zones.back().expect("finished zone").id;
        let range = terminal
            .finished_output_range(zone_id)
            .expect("spaces still have exact raw provenance");
        assert!(range.start.col < range.end.col);
        terminal.process_input(b"\r\n\r\n\r\n");
        assert!(terminal.scrollback.iter().any(|line| {
            line.raw_row_id() == range.start.row && line.reflow_content_len() == range.start.col
        }));

        let identity = terminal.get_projected_viewport(true);
        let mut policy = super::ProjectionPolicy::new();
        assert!(policy.collapse(zone_id));
        let projected = terminal.get_projected_viewport_with_policy(true, &policy, 0);

        assert!(std::sync::Arc::ptr_eq(&identity, &projected));
        assert_eq!(projected.mode(), super::ProjectionMode::Identity);
        assert!(projected.effective_collapsed().is_empty());
    }

    #[test]
    fn transformed_viewport_materializes_summary_origins_and_same_row_suffix() {
        let mut terminal = TerminalState::new(20, 6);
        terminal.process_input(
            "\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07中Z\x1b]133;D;0\x07界$ next".as_bytes(),
        );
        let zone_id = terminal.command_zones.back().expect("finished zone").id;
        let range = terminal
            .finished_output_range(zone_id)
            .expect("exact output range");
        let mut policy = super::ProjectionPolicy::new();
        assert!(policy.collapse(zone_id));
        terminal.vt.screen.current_bg = Color::Red;
        let viewport = terminal.get_projected_viewport_with_policy(true, &policy, 2);

        assert_eq!(viewport.mode(), super::ProjectionMode::Transformed);
        assert!(!viewport.is_identity());
        assert_eq!(viewport.policy_revision(), policy.revision());
        assert_eq!(
            viewport.effective_collapsed(),
            &std::collections::BTreeSet::from([zone_id])
        );
        assert_eq!(viewport.document_rows(), 8);
        assert_eq!(viewport.document_start(), 0);
        assert_eq!(viewport.max_scroll_offset(), 2);
        let summary_row = viewport
            .row_kinds()
            .iter()
            .position(|kind| matches!(kind, super::ProjectedRowKind::CollapsedSummary { .. }))
            .expect("summary row visible");
        assert!(viewport.cells()[summary_row]
            .iter()
            .all(|cell| *cell == TerminalCell::default()));
        assert_eq!(
            viewport.view_to_raw(super::ViewportCell {
                row: summary_row,
                col: 0,
            }),
            None
        );
        assert_eq!(
            viewport.raw_to_view(super::RawCellOrigin {
                row: range.start.row,
                col: range.start.col,
            }),
            None,
            "hidden output has no projected origin"
        );
        let suffix = viewport
            .raw_to_view(super::RawCellOrigin {
                row: range.end.row,
                col: range.end.col,
            })
            .expect("same-row suffix remains mapped");
        assert_eq!(
            viewport.raw_range_to_view(
                super::RawCellOrigin {
                    row: range.end.row,
                    col: range.end.col,
                },
                2,
            ),
            Some(suffix),
            "one affine suffix span maps in one logarithmic query"
        );
        assert_eq!(
            viewport.raw_range_to_view(
                super::RawCellOrigin {
                    row: range.start.row,
                    col: range.start.col.saturating_sub(1),
                },
                range
                    .end
                    .col
                    .saturating_sub(range.start.col)
                    .saturating_add(2),
            ),
            None,
            "a raw range must not bridge the collapsed output hole"
        );
        assert_eq!(
            viewport.raw_range_to_view(
                super::RawCellOrigin {
                    row: range.end.row,
                    col: range.end.col,
                },
                0,
            ),
            None
        );
        assert_eq!(
            viewport.raw_range_to_view(
                super::RawCellOrigin {
                    row: range.end.row,
                    col: usize::MAX,
                },
                1,
            ),
            None,
            "overflowing half-open ranges fail closed"
        );
        assert_eq!(suffix.col, range.end.col);
        assert_eq!(viewport.cells()[suffix.row][suffix.col].character, '界');
        assert_eq!(viewport.view_document_row(summary_row), Some(1));

        terminal.select_line_in_projection(&viewport, suffix.row);
        let selected_suffix = terminal
            .copy_selection()
            .expect("suffix-only line selection");
        assert!(selected_suffix.contains("界$ next"));
        assert!(!selected_suffix.contains('中'));
    }

    #[test]
    fn transformed_viewport_late_materializer_decodes_only_visible_unique_history() {
        let mut terminal = TerminalState::new(80, 2);
        terminal.set_max_scrollback(10_001);
        let mut cells = vec![TerminalCell::default(); 80];
        cells[0].character = 'x';
        cells[0].foreground = Color::Red;
        for _ in 0..10_000 {
            terminal
                .push_scrollback_compressed(ScrollbackLine::compress_frost_legacy(&cells, false));
        }
        let identity = terminal.identity_projection_plan(80);
        let absolute = 5_000;
        let row = terminal.scrollback[absolute].raw_row_id();
        let collapse = super::ResolvedCollapse {
            range: super::FinishedOutputRange {
                zone_id: 77,
                start: super::RawCellBoundary { row, col: 0 },
                end: super::RawCellBoundary { row, col: 1 },
            },
            start_absolute: absolute,
            end_absolute: absolute,
        };
        let plan = identity.splice_collapses(&[collapse], 2);
        let summary_row = plan
            .rows
            .iter()
            .position(|row| matches!(row.kind, super::ProjectedRowKind::CollapsedSummary { .. }))
            .expect("summary in full plan");
        let max_start = plan
            .rows
            .len()
            .saturating_sub(terminal.vt.screen.grid.rows());
        let offset = max_start.saturating_sub(summary_row.min(max_start));

        super::PROJECTED_HISTORY_DECOMPRESS_COUNT.with(|count| count.set(0));
        let materialized =
            terminal.materialize_projection_plan(&plan, offset, terminal.vt.screen.grid.rows(), 80);
        assert_eq!(materialized.document_start, summary_row);
        assert!(matches!(
            materialized.row_kinds[0],
            super::ProjectedRowKind::CollapsedSummary { .. }
        ));
        assert!(materialized
            .provenance
            .origin_spans
            .iter()
            .all(|span| span.raw_row != row));
        assert_eq!(
            super::PROJECTED_HISTORY_DECOMPRESS_COUNT.with(|count| count.get()),
            1,
            "summary source stays cold and the one visible raw row decodes once"
        );
    }

    #[test]
    fn projected_structural_padding_ignores_the_live_sgr_background() {
        let mut terminal = TerminalState::new(6, 2);
        terminal.vt.screen.current_bg = Color::Red;
        let plan = terminal.identity_projection_plan(6);
        let materialized = terminal.materialize_projection_plan(&plan, 0, 4, 6);

        assert_eq!(materialized.top_padding, 0, "short history is top aligned");
        for row in &materialized.cells[2..] {
            assert!(row.iter().all(|cell| *cell == TerminalCell::default()));
        }
        assert!(materialized.row_kinds[2..]
            .iter()
            .all(|kind| *kind == super::ProjectedRowKind::Padding));
        assert!(materialized.document_row_map[2..]
            .iter()
            .all(Option::is_none));
        assert!(materialized.provenance.row_sources[2..]
            .iter()
            .all(Option::is_none));
        assert!(materialized
            .provenance
            .origin_spans
            .iter()
            .all(|span| span.view_row < 2));
    }

    #[test]
    fn transformed_plan_cache_survives_view_scroll_and_ordinary_cell_updates() {
        let mut terminal = TerminalState::new(20, 6);
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07output\x1b]133;D;0\x07",
        );
        let zone_id = terminal.command_zones.back().expect("finished zone").id;
        let mut policy = super::ProjectionPolicy::new();
        assert!(policy.collapse(zone_id));
        super::PROJECTION_PLAN_BUILD_COUNT.with(|count| count.set(0));

        let first = terminal.get_projected_viewport_with_policy(true, &policy, 2);
        let cached = terminal.get_projected_viewport_with_policy(true, &policy, 2);
        assert!(std::sync::Arc::ptr_eq(&first, &cached));
        let _scrolled = terminal.get_projected_viewport_with_policy(true, &policy, 1);
        terminal.process_batch(b"!");
        let updated = terminal.get_projected_viewport_with_policy(true, &policy, 1);
        assert!(!std::sync::Arc::ptr_eq(&_scrolled, &updated));
        assert!(updated
            .cells()
            .iter()
            .flatten()
            .any(|cell| cell.character == '!'));
        assert_eq!(
            super::PROJECTION_PLAN_BUILD_COUNT.with(|count| count.get()),
            1,
            "scroll and cell content updates reuse the full-document plan"
        );
    }

    #[test]
    fn projection_view_state_preserves_bottom_and_raw_or_summary_top_anchor() {
        let mut terminal = TerminalState::new(12, 4);
        for index in 0..8 {
            terminal.process_input(
                format!(
                    "\x1b]133;A\x07$ \x1b]133;B\x07c{index}\r\n\x1b]133;C\x07out{index}\r\n\x1b]133;D;0\x07"
                )
                .as_bytes(),
            );
        }
        let zone_id = terminal.command_zones[3].id;
        let range = terminal
            .finished_output_range(zone_id)
            .expect("exact middle output");
        let mut policy = super::ProjectionPolicy::new();
        assert!(policy.collapse(zone_id));

        let mut bottom = super::ProjectionViewState::new();
        let bottom_view = terminal.get_projected_viewport_with_state(true, &policy, &mut bottom);
        assert_eq!(bottom.offset_from_bottom(), 0);
        assert_eq!(bottom_view.scroll_offset(), 0);
        terminal.process_input(b"tail");
        let appended = terminal.get_projected_viewport_with_state(true, &policy, &mut bottom);
        assert_eq!(appended.scroll_offset(), 0, "bottom continues following");

        let summary_document_row = terminal
            .cached_collapsed_projection_plan(12, &policy)
            .expect("effective collapse plan")
            .summary_row(zone_id)
            .expect("summary in document");
        let max_start = appended
            .document_rows()
            .saturating_sub(terminal.vt.screen.grid.rows());
        let summary_offset = max_start.saturating_sub(summary_document_row.min(max_start));
        bottom.set_offset(summary_offset, &appended);
        let summary_top = terminal.get_projected_viewport_with_state(true, &policy, &mut bottom);
        assert!(matches!(
            summary_top.row_kinds()[summary_top.top_padding],
            super::ProjectedRowKind::CollapsedSummary { .. }
        ));

        assert!(policy.expand(zone_id));
        let expanded = terminal.get_projected_viewport_with_state(true, &policy, &mut bottom);
        let output_start = expanded
            .raw_to_view(super::RawCellOrigin {
                row: range.start.row,
                col: range.start.col,
            })
            .expect("summary anchor expands to output start");
        assert_eq!(output_start.row, expanded.top_padding);
        assert_ne!(expanded.mode(), super::ProjectionMode::Transformed);
    }

    #[test]
    fn expanding_blank_output_start_preserves_summary_top_with_other_collapse() {
        let mut terminal = TerminalState::new(12, 2);
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07one\r\n\x1b]133;C\x07\r\nout-one\r\n\x1b]133;D;0\x07",
        );
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07two\r\n\x1b]133;C\x07out-two\r\n\x1b]133;D;0\x07",
        );
        let first_id = terminal.command_zones[0].id;
        let second_id = terminal.command_zones[1].id;
        let first_range = terminal
            .finished_output_range(first_id)
            .expect("first output provenance");
        let identity = terminal.identity_projection_plan(12);
        let start_placement = identity
            .raw_rows
            .iter()
            .find(|placement| placement.raw_row == first_range.start.row)
            .expect("blank output-start row retained");
        assert!(
            identity.rows[start_placement.first_view_row.expect("blank row mapped")]
                .raw_slices
                .is_empty()
        );

        let mut policy = super::ProjectionPolicy::new();
        assert!(policy.collapse(first_id));
        assert!(policy.collapse(second_id));
        let mut state = super::ProjectionViewState::new();
        let initial = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        let summary_document_row = terminal
            .cached_collapsed_projection_plan(12, &policy)
            .expect("effective collapse plan")
            .summary_row(first_id)
            .expect("first summary");
        let max_start = initial
            .document_rows()
            .saturating_sub(terminal.vt.screen.grid.rows());
        state.set_offset(
            max_start.saturating_sub(summary_document_row.min(max_start)),
            &initial,
        );
        let summary_top = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert!(matches!(
            summary_top.row_kinds()[summary_top.top_padding],
            super::ProjectedRowKind::CollapsedSummary { key, .. } if key.zone_id == first_id
        ));

        assert!(policy.expand(first_id));
        let expanded = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert_eq!(expanded.mode(), super::ProjectionMode::Transformed);
        assert_eq!(
            expanded
                .raw_row_view_bounds(first_range.start.row)
                .map(|bounds| bounds.0),
            Some(expanded.top_padding),
            "a summary anchored to an empty raw row expands back to that row"
        );
    }

    #[test]
    fn projection_view_state_scroll_is_projection_owned_and_bypass_parks_it() {
        let mut terminal = TerminalState::new(12, 4);
        for index in 0..6 {
            terminal.process_input(
                format!(
                    "\x1b]133;A\x07$ \x1b]133;B\x07c{index}\r\n\x1b]133;C\x07out{index}\r\n\x1b]133;D;0\x07"
                )
                .as_bytes(),
            );
        }
        let zone_id = terminal.command_zones[2].id;
        let mut policy = super::ProjectionPolicy::new();
        assert!(policy.collapse(zone_id));
        let raw_offset = terminal.scroll_offset;
        let mut state = super::ProjectionViewState::new();
        let view = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        state.scroll(3, &view);
        let scrolled = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert_eq!(
            scrolled.scroll_offset(),
            3.min(scrolled.max_scroll_offset())
        );
        assert_eq!(
            terminal.scroll_offset, raw_offset,
            "raw PTY scroll is untouched"
        );

        let parked_offset = state.offset_from_bottom();
        let bypass = terminal.get_projected_viewport_with_state(false, &policy, &mut state);
        assert_eq!(bypass.mode(), super::ProjectionMode::Bypass);
        assert_eq!(state.offset_from_bottom(), parked_offset);
    }

    #[test]
    fn projected_selection_survives_output_while_a_block_is_collapsed() {
        // Before re-anchoring, one scrolling output line rebuilt the plan and
        // wiped the highlight — so a drag-selection could not survive a
        // background job printing a single line while any block was folded.
        let mut terminal = TerminalState::new(24, 8);
        for (command, output) in [("one", "LEFT"), ("two", "SECRET"), ("three", "RIGHT")] {
            terminal.process_input(
                format!(
                    "\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n\x1b]133;C\x07{output}\r\n\x1b]133;D;0\x07"
                )
                .as_bytes(),
            );
        }
        let hidden_id = terminal.command_zones[1].id;
        for i in 0..12 {
            terminal.process_input(format!("F{i} filler\r\n").as_bytes());
        }
        terminal.process_input(b"MARKONE\r\nMARKTWO\r\n");
        assert!(!terminal.scrollback.is_empty(), "fixture needs scrollback");

        let mut policy = super::ProjectionPolicy::new();
        assert!(policy.collapse(hidden_id));
        let mut state = super::ProjectionViewState::new();
        let viewport = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        let locate = |needle: char| {
            viewport
                .cells()
                .iter()
                .enumerate()
                .find_map(|(row, cells)| {
                    cells
                        .iter()
                        .position(|cell| cell.character == needle)
                        .map(|col| (row, col))
                })
                .expect("visible endpoint")
        };
        terminal.start_selection_in_projection(
            &viewport,
            locate('M'),
            super::SelectionMode::Normal,
        );
        terminal.update_selection_in_projection(&viewport, locate('W'));
        let before = terminal.copy_selection().expect("selection copies");
        assert!(before.contains("MARKONE"));

        // One ordinary output line, no keystroke, collapse still active.
        super::PROJECTION_PLAN_BUILD_COUNT.with(|count| count.set(0));
        terminal.process_input(b"tick\r\n");
        let _ = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert_eq!(
            super::PROJECTION_PLAN_BUILD_COUNT.with(|count| count.get()),
            1,
            "fixture must actually rebuild the plan"
        );

        assert!(
            terminal.has_text_selection(),
            "the highlight must survive a line of output"
        );
        let after = terminal.copy_selection().expect("selection still copies");
        // Trailing blanks differ once a row migrates from the live grid into
        // scrollback, so compare the text, not the padding.
        assert!(
            after
                .lines()
                .map(str::trim_end)
                .eq(before.lines().map(str::trim_end)),
            "re-anchored onto different text: {before:?} -> {after:?}"
        );
        // The collapsed block must stay hidden through the round trip.
        assert!(!after.contains("SECRET"));
    }

    #[test]
    fn projected_selection_reanchor_refuses_every_case_that_would_shift_it() {
        let build = || {
            let mut terminal = TerminalState::new(24, 8);
            for (command, output) in [("one", "LEFT"), ("two", "SECRET"), ("three", "RIGHT")] {
                terminal.process_input(
                    format!(
                        "\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n\x1b]133;C\x07{output}\r\n\x1b]133;D;0\x07"
                    )
                    .as_bytes(),
                );
            }
            let hidden_id = terminal.command_zones[1].id;
            for i in 0..12 {
                terminal.process_input(format!("F{i} filler\r\n").as_bytes());
            }
            terminal.process_input(b"MARKONE\r\nMARKTWO\r\n");
            (terminal, hidden_id)
        };
        let locate = |viewport: &super::ProjectedViewport, needle: char| {
            viewport
                .cells()
                .iter()
                .enumerate()
                .find_map(|(row, cells)| {
                    cells
                        .iter()
                        .position(|cell| cell.character == needle)
                        .map(|col| (row, col))
                })
                .expect("visible endpoint")
        };

        // Block (column) mode: only the endpoints would be re-anchored while
        // the rows between them are re-planned, so the rectangle could cover
        // characters that were never dragged over. Dropping is the safe answer.
        let (mut terminal, hidden_id) = build();
        let mut policy = super::ProjectionPolicy::new();
        assert!(policy.collapse(hidden_id));
        let mut state = super::ProjectionViewState::new();
        let viewport = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        let (start, end) = (locate(&viewport, 'M'), locate(&viewport, 'W'));
        terminal.start_selection_in_projection(&viewport, start, super::SelectionMode::Block);
        terminal.update_selection_in_projection(&viewport, end);
        assert!(terminal.has_text_selection());
        terminal.process_input(b"tick\r\n");
        let _ = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert!(
            !terminal.has_text_selection(),
            "a column selection must not be carried across a re-plan"
        );

        // Un-hiding a block would put rows the user never dragged over between
        // the endpoints.
        let (mut terminal, hidden_id) = build();
        let mut policy = super::ProjectionPolicy::new();
        assert!(policy.collapse(hidden_id));
        let mut state = super::ProjectionViewState::new();
        let viewport = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        let (start, end) = (locate(&viewport, 'M'), locate(&viewport, 'W'));
        terminal.start_selection_in_projection(&viewport, start, super::SelectionMode::Normal);
        terminal.update_selection_in_projection(&viewport, end);
        assert!(terminal.has_text_selection());
        assert!(policy.expand(hidden_id));
        let _ = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert!(
            !terminal.has_text_selection(),
            "changing what is hidden must drop the selection"
        );
    }

    #[test]
    fn projected_selection_copy_skips_hidden_output_and_summary_rows() {
        let mut terminal = TerminalState::new(24, 12);
        for (command, output) in [("one", "LEFT"), ("two", "SECRET"), ("three", "RIGHT")] {
            terminal.process_input(
                format!(
                    "\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n\x1b]133;C\x07{output}\r\n\x1b]133;D;0\x07"
                )
                .as_bytes(),
            );
        }
        let hidden_id = terminal.command_zones[1].id;
        let mut policy = super::ProjectionPolicy::new();
        assert!(policy.collapse(hidden_id));
        let mut state = super::ProjectionViewState::new();
        let viewport = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        let locate = |needle: char| {
            viewport
                .cells()
                .iter()
                .enumerate()
                .find_map(|(row, cells)| {
                    cells
                        .iter()
                        .position(|cell| cell.character == needle)
                        .map(|col| (row, col))
                })
                .expect("visible endpoint")
        };
        let locate_last = |needle: char| {
            viewport
                .cells()
                .iter()
                .enumerate()
                .rev()
                .find_map(|(row, cells)| {
                    cells
                        .iter()
                        .rposition(|cell| cell.character == needle)
                        .map(|col| (row, col))
                })
                .expect("visible endpoint")
        };
        let start = locate('L');
        let end = locate_last('T');

        terminal.start_selection_in_projection(&viewport, start, super::SelectionMode::Normal);
        terminal.update_selection_in_projection(&viewport, end);
        let copied = terminal.copy_selection().expect("projected selection");

        assert!(copied.contains("LEFT"));
        assert!(copied.contains("RIGHT"));
        assert!(!copied.contains("SECRET"));
        assert!(copied.contains('\n'));
        assert_eq!(copied.lines().count(), 4);
        assert!(copied.lines().all(|line| !line.trim().is_empty()));
        assert!(terminal.has_text_selection());

        terminal.on_resize(24, 10);
        assert_eq!(
            terminal.copy_selection(),
            None,
            "a structural source change invalidates the old projected selection"
        );

        assert!(policy.expand(hidden_id));
        let _identity = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert!(!terminal.has_text_selection());
        assert_eq!(terminal.copy_selection(), None);
    }

    #[test]
    fn projection_returns_keep_selection_coordinate_spaces_mutually_exclusive() {
        let mut terminal = TerminalState::new(24, 12);
        for (command, output) in [("one", "SECRET"), ("two", "VISIBLE")] {
            terminal.process_input(
                format!(
                    "\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n\x1b]133;C\x07{output}\r\n\x1b]133;D;0\x07"
                )
                .as_bytes(),
            );
        }
        let hidden_id = terminal.command_zones[0].id;
        let second_id = terminal.command_zones[1].id;
        let hidden_range = terminal
            .finished_output_range(hidden_id)
            .expect("hidden output range");
        let hidden_absolute = terminal.command_zones[0]
            .output_start
            .expect("hidden absolute row");
        let mut policy = super::ProjectionPolicy::new();
        assert!(policy.collapse(hidden_id));
        let mut state = super::ProjectionViewState::new();
        let transformed = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        let (visible_row, visible_col) = transformed
            .cells()
            .iter()
            .enumerate()
            .find_map(|(row, cells)| {
                cells
                    .iter()
                    .position(|cell| cell.character == 'V')
                    .map(|col| (row, col))
            })
            .expect("visible projected word");
        terminal.select_word_in_projection(&transformed, visible_row, visible_col);
        assert_eq!(terminal.copy_selection().as_deref(), Some("VISIBLE"));

        let same_plan =
            terminal.get_projected_viewport_with_policy(true, &policy, transformed.scroll_offset());
        assert_eq!(same_plan.plan_revision, transformed.plan_revision);
        assert_eq!(terminal.copy_selection().as_deref(), Some("VISIBLE"));

        let bypass = terminal.get_projected_viewport_with_state(false, &policy, &mut state);
        assert_eq!(bypass.mode(), super::ProjectionMode::Bypass);
        assert!(terminal.projected_selection.is_none());
        terminal.select_text(
            (hidden_absolute, hidden_range.start.col),
            (hidden_absolute, hidden_range.end.col.saturating_sub(1)),
        );
        assert!(terminal
            .copy_selection()
            .is_some_and(|text| text.contains("SECRET")));
        let _bypass_again = terminal.get_projected_viewport(false);
        assert!(
            terminal.selection.is_some(),
            "bypass preserves raw selection"
        );
        assert!(terminal.projected_selection.is_none());

        let transformed_again =
            terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert_eq!(transformed_again.plan_revision, transformed.plan_revision);
        assert!(
            terminal.selection.is_none(),
            "transformed clears raw selection"
        );
        assert!(terminal.projected_selection.is_none());
        assert_eq!(terminal.copy_selection(), None);

        let (visible_row, visible_col) = transformed_again
            .cells()
            .iter()
            .enumerate()
            .find_map(|(row, cells)| {
                cells
                    .iter()
                    .position(|cell| cell.character == 'V')
                    .map(|col| (row, col))
            })
            .expect("visible projected word after return");
        terminal.select_word_in_projection(&transformed_again, visible_row, visible_col);
        assert!(terminal.projected_selection.is_some());
        assert!(policy.collapse(second_id));
        let changed = terminal.get_projected_viewport_with_policy(true, &policy, 0);
        assert_eq!(changed.mode(), super::ProjectionMode::Transformed);
        assert!(
            terminal.projected_selection.is_none(),
            "new plan clears projected selection"
        );
        assert!(terminal.selection.is_none());
    }

    #[test]
    fn projected_empty_raw_row_selects_but_padding_and_summary_do_not() {
        let mut terminal = TerminalState::new(12, 6);
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07one\r\n\x1b]133;C\x07\r\nout\r\n\x1b]133;D;0\x07",
        );
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07two\r\n\x1b]133;C\x07hide\r\n\x1b]133;D;0\x07",
        );
        let first_range = terminal
            .finished_output_range(terminal.command_zones[0].id)
            .expect("blank output start");
        let hidden_id = terminal.command_zones[1].id;
        let mut policy = super::ProjectionPolicy::new();
        assert!(policy.collapse(hidden_id));
        let mut state = super::ProjectionViewState::new();
        let viewport = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        let blank_row = viewport
            .raw_row_view_bounds(first_range.start.row)
            .expect("empty raw row provenance")
            .0;
        terminal.start_selection_in_projection(
            &viewport,
            (blank_row, 0),
            super::SelectionMode::Normal,
        );
        terminal.update_selection_in_projection(&viewport, (blank_row, 5));
        assert!(terminal.has_text_selection());
        assert_eq!(terminal.copy_selection().as_deref(), Some("      "));

        let summary = viewport
            .row_kinds()
            .iter()
            .position(|kind| matches!(kind, super::ProjectedRowKind::CollapsedSummary { .. }))
            .expect("summary visible");
        terminal.start_selection_in_projection(
            &viewport,
            (summary, 0),
            super::SelectionMode::Normal,
        );
        assert!(!terminal.has_text_selection());
    }

    #[test]
    fn projected_wide_selection_highlights_body_and_continuation() {
        let mut terminal = TerminalState::new(12, 6);
        terminal.process_input(
            "\x1b]133;A\x07$ \x1b]133;B\x07one\r\n\x1b]133;C\x07中\r\n\x1b]133;D;0\x07".as_bytes(),
        );
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07two\r\n\x1b]133;C\x07hide\r\n\x1b]133;D;0\x07",
        );
        let hidden_id = terminal.command_zones[1].id;
        let mut policy = super::ProjectionPolicy::new();
        assert!(policy.collapse(hidden_id));
        let mut state = super::ProjectionViewState::new();
        let viewport = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        let (row, body) = viewport
            .cells()
            .iter()
            .enumerate()
            .find_map(|(row, cells)| {
                cells
                    .iter()
                    .position(|cell| cell.character == '中')
                    .map(|col| (row, col))
            })
            .expect("wide glyph visible");
        assert!(viewport.cells()[row][body + 1].flags.wide_continuation());

        terminal.start_selection_in_projection(
            &viewport,
            (row, body + 1),
            super::SelectionMode::Normal,
        );

        assert_eq!(terminal.copy_selection().as_deref(), Some("中"));
        assert_eq!(
            terminal.row_selection_cols_in_projection(&viewport, row),
            Some((body, body + 1))
        );
    }

    #[test]
    fn reveal_collapsed_summary_moves_projected_state_without_expanding_policy() {
        let mut terminal = TerminalState::new(20, 4);
        for index in 0..7 {
            terminal.process_input(
                format!(
                    "\x1b]133;A\x07$ \x1b]133;B\x07c{index}\r\n\x1b]133;C\x07out{index}\r\n\x1b]133;D;0\x07"
                )
                .as_bytes(),
            );
        }
        let zone_id = terminal.command_zones[2].id;
        let mut policy = super::ProjectionPolicy::new();
        assert!(policy.collapse(zone_id));
        let revision = policy.revision();
        let mut state = super::ProjectionViewState::new();

        assert!(terminal.reveal_collapsed_summary(&policy, &mut state, zone_id));
        assert!(policy.is_collapsed(zone_id));
        assert_eq!(policy.revision(), revision, "reveal never expands policy");
        assert!(!state.follow_bottom);
        assert!(state.last_plan_key.is_some());
        assert!(matches!(
            state.top_anchor,
            Some(super::ProjectedTopAnchor::Summary { zone_id: id, .. }) if id == zone_id
        ));

        let revealed = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert!(revealed.row_kinds().iter().any(|kind| matches!(
            kind,
            super::ProjectedRowKind::CollapsedSummary { key, .. } if key.zone_id == zone_id
        )));
        assert!(policy.is_collapsed(zone_id));

        let parked = state.offset_from_bottom();
        assert!(!terminal.reveal_collapsed_summary(&policy, &mut state, u64::MAX));
        assert_eq!(state.offset_from_bottom(), parked);
    }

    #[test]
    fn hidden_raw_match_requires_explicit_expand_before_reveal() {
        let mut terminal = TerminalState::new(20, 3);
        for (command, output) in [("one", "hidden-one"), ("two", "hidden-two")] {
            terminal.process_input(
                format!(
                    "\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n\x1b]133;C\x07{output}\r\n\x1b]133;D;0\x07"
                )
                .as_bytes(),
            );
        }
        let first_id = terminal.command_zones[0].id;
        let second_id = terminal.command_zones[1].id;
        let first_range = terminal
            .finished_output_range(first_id)
            .expect("first exact output");
        let origin = super::RawCellOrigin {
            row: first_range.start.row,
            col: first_range.start.col,
        };
        let mut policy = super::ProjectionPolicy::new();
        assert!(policy.collapse(first_id));
        assert!(policy.collapse(second_id));
        let mut state = super::ProjectionViewState::new();
        let collapsed = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert_eq!(
            terminal.locate_raw_cell_in_projection(&collapsed, origin),
            super::ProjectedRawCellLocation::Hidden { zone_id: first_id }
        );
        assert!(!terminal.reveal_raw_cell_in_projection(&policy, &mut state, origin));

        assert!(policy.expand(first_id));
        assert!(terminal.reveal_raw_cell_in_projection(&policy, &mut state, origin));
        let revealed = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert!(matches!(
            terminal.locate_raw_cell_in_projection(&revealed, origin),
            super::ProjectedRawCellLocation::Visible(_)
        ));
        assert!(revealed.effective_collapsed().contains(&second_id));
    }

    #[test]
    fn raw_row_identity_follows_grid_rows_into_scrollback_and_survives_trim() {
        let mut terminal = TerminalState::new(4, 2);
        terminal.vt.screen.grid[0][0].character = 'A';
        terminal.vt.screen.grid[1][0].character = 'B';
        let first = terminal.vt.screen.grid.raw_row_id(0).expect("first row id");
        let second = terminal
            .vt
            .screen
            .grid
            .raw_row_id(1)
            .expect("second row id");
        terminal.vt.screen.cursor_row = 1;

        terminal.process_batch(b"\n");
        assert_eq!(terminal.scrollback[0].raw_row_id(), first);
        assert_eq!(terminal.vt.screen.grid.raw_row_id(0), Some(second));
        let fresh_bottom = terminal
            .vt
            .screen
            .grid
            .raw_row_id(1)
            .expect("fresh blank row");
        assert_ne!(fresh_bottom, first);
        assert_ne!(fresh_bottom, second);

        terminal.vt.screen.grid[1][0].character = 'C';
        terminal.process_batch(b"\n");
        assert_eq!(terminal.scrollback[1].raw_row_id(), second);
        terminal.set_max_scrollback(1);
        assert_eq!(terminal.scrollback.len(), 1);
        assert_eq!(terminal.scrollback[0].raw_row_id(), second);

        terminal.set_scroll_offset(1);
        let projection = terminal.get_projected_viewport(true);
        assert_eq!(
            projection.raw_to_view(super::RawCellOrigin { row: first, col: 0 }),
            None,
            "trimmed identities must fail closed"
        );
        assert!(projection
            .raw_to_view(super::RawCellOrigin {
                row: second,
                col: 0,
            })
            .is_some());
    }

    #[test]
    fn inserted_deleted_and_reverse_indexed_rows_move_identity_with_content() {
        let mut inserted = TerminalState::new(3, 4);
        let before: Vec<_> = (0..4)
            .map(|row| inserted.vt.screen.grid.raw_row_id(row).unwrap())
            .collect();
        inserted.process_batch(b"\x1b[2;1H\x1b[L");
        assert_eq!(inserted.vt.screen.grid.raw_row_id(0), Some(before[0]));
        assert_ne!(inserted.vt.screen.grid.raw_row_id(1), Some(before[1]));
        assert_eq!(inserted.vt.screen.grid.raw_row_id(2), Some(before[1]));
        assert_eq!(inserted.vt.screen.grid.raw_row_id(3), Some(before[2]));

        let mut deleted = TerminalState::new(3, 4);
        let before: Vec<_> = (0..4)
            .map(|row| deleted.vt.screen.grid.raw_row_id(row).unwrap())
            .collect();
        deleted.process_batch(b"\x1b[2;1H\x1b[M");
        assert_eq!(deleted.vt.screen.grid.raw_row_id(0), Some(before[0]));
        assert_eq!(deleted.vt.screen.grid.raw_row_id(1), Some(before[2]));
        assert_eq!(deleted.vt.screen.grid.raw_row_id(2), Some(before[3]));
        assert!(!before.contains(&deleted.vt.screen.grid.raw_row_id(3).unwrap()));

        let mut reverse_indexed = TerminalState::new(3, 4);
        let before: Vec<_> = (0..4)
            .map(|row| reverse_indexed.vt.screen.grid.raw_row_id(row).unwrap())
            .collect();
        reverse_indexed.process_batch(b"\x1b[1;1H\x1bM");
        assert!(!before.contains(&reverse_indexed.vt.screen.grid.raw_row_id(0).unwrap()));
        assert_eq!(
            reverse_indexed.vt.screen.grid.raw_row_id(1),
            Some(before[0])
        );
        assert_eq!(
            reverse_indexed.vt.screen.grid.raw_row_id(2),
            Some(before[1])
        );
        assert_eq!(
            reverse_indexed.vt.screen.grid.raw_row_id(3),
            Some(before[2])
        );
    }

    #[test]
    fn repeated_line_edits_keep_physical_wraps_and_frost_identity_order() {
        let mut terminal = TerminalState::new(3, 6);
        for (row, marker) in "ABCDEF".chars().enumerate() {
            terminal.vt.screen.grid[row][0].character = marker;
        }
        let wraps = [true, false, true, false, true, false];
        terminal.vt.screen.grid.row_wrapped.copy_from_slice(&wraps);
        let ids = terminal.vt.screen.grid.row_ids().to_vec();
        let revision = terminal.vt.screen.grid.identity_revision();

        // Rows two through five are the scroll region. Begin editing at row three.
        terminal.process_batch(b"\x1b[2;5r\x1b[3;1H\x1b[2L");
        assert_eq!(terminal.vt.screen.grid.row_wrapped.as_slice(), wraps);
        assert_eq!(terminal.vt.screen.grid.identity_revision(), revision + 2);
        assert_eq!(terminal.vt.screen.grid[2][0].character, ' ');
        assert_eq!(terminal.vt.screen.grid[3][0].character, ' ');
        assert_eq!(terminal.vt.screen.grid[4][0].character, 'C');
        let inserted = terminal.vt.screen.grid.row_ids();
        assert_eq!(
            [inserted[0], inserted[1], inserted[4], inserted[5]],
            [ids[0], ids[1], ids[2], ids[5]]
        );
        assert!(inserted[2] > inserted[3] && inserted[3] > ids[5]);

        terminal.process_batch(b"\x1b[2M");
        assert_eq!(terminal.vt.screen.grid.row_wrapped.as_slice(), wraps);
        assert_eq!(terminal.vt.screen.grid.identity_revision(), revision + 4);
        assert_eq!(terminal.vt.screen.grid[2][0].character, 'C');
        assert_eq!(terminal.vt.screen.grid[3][0].character, ' ');
        assert_eq!(terminal.vt.screen.grid[4][0].character, ' ');
        let deleted = terminal.vt.screen.grid.row_ids();
        assert_eq!(
            [deleted[0], deleted[1], deleted[2], deleted[5]],
            [ids[0], ids[1], ids[2], ids[5]]
        );
        assert!(deleted[4] > deleted[3] && deleted[3] > ids[5]);
        assert!(terminal.scrollback.is_empty());
    }

    #[test]
    fn resize_preserves_retained_rows_but_normalization_reidentifies_history() {
        let mut terminal = TerminalState::new(5, 4);
        for row in 0..4 {
            terminal.vt.screen.grid[row][0].character = char::from(b'A' + row as u8);
        }
        let before: Vec<_> = (0..4)
            .map(|row| terminal.vt.screen.grid.raw_row_id(row).expect("row id"))
            .collect();
        terminal.vt.screen.cursor_row = 3;
        terminal.on_resize(5, 2);

        assert_eq!(terminal.scrollback[0].raw_row_id(), before[0]);
        assert_eq!(terminal.scrollback[1].raw_row_id(), before[1]);
        assert_eq!(terminal.vt.screen.grid.raw_row_id(0), Some(before[2]));
        assert_eq!(terminal.vt.screen.grid.raw_row_id(1), Some(before[3]));

        let retained_grid_ids = [before[2], before[3]];
        terminal.on_resize(5, 4);
        assert_eq!(
            terminal.vt.screen.grid.raw_row_id(0),
            Some(retained_grid_ids[0])
        );
        assert_eq!(
            terminal.vt.screen.grid.raw_row_id(1),
            Some(retained_grid_ids[1])
        );
        assert!(!retained_grid_ids.contains(&terminal.vt.screen.grid.raw_row_id(2).unwrap()));
        assert!(!retained_grid_ids.contains(&terminal.vt.screen.grid.raw_row_id(3).unwrap()));

        let old_history_ids: Vec<_> = terminal
            .scrollback
            .iter()
            .map(ScrollbackLine::raw_row_id)
            .collect();
        terminal.start_selection((0, 0));
        assert!(terminal.normalize_scrollback_width());
        assert!(terminal.selection.is_none());
        assert!(terminal
            .scrollback
            .iter()
            .all(|line| !old_history_ids.contains(&line.raw_row_id())));

        terminal.set_scroll_offset(terminal.scrollback.len());
        let projection = terminal.get_projected_viewport(true);
        for old in old_history_ids {
            assert_eq!(
                projection.raw_to_view(super::RawCellOrigin { row: old, col: 0 }),
                None,
                "physically normalized origins must fail closed"
            );
        }
    }

    #[test]
    fn history_projection_preserves_soft_wrap_wide_origins_and_padding() {
        for cols in 1..=8 {
            let mut terminal = TerminalState::new(cols, 3);
            let mut first = vec![TerminalCell::default(); 4];
            first[0].character = 'A';
            first[1].character = '中';
            first[1].flags.set_wide(true);
            first[2].flags.set_wide_continuation(true);
            first[3].character = 'B';
            let mut second = vec![TerminalCell::default(); 4];
            second[0].character = 'C';
            let first_line = ScrollbackLine::compress_frost_legacy(&first, true);
            let first_id = first_line.raw_row_id();
            let second_line = ScrollbackLine::compress_frost_legacy(&second, false);
            terminal.push_scrollback_compressed(first_line);
            terminal.push_scrollback_compressed(second_line);
            terminal.set_scroll_offset(terminal.scrollback.len());

            let expected = terminal.get_visible_cells();
            let projection = terminal.get_projected_viewport(true);
            assert!(projection.is_identity());
            assert!(!projection.uses_identity_fast_path());
            assert_eq!(projection.cells(), expected.as_ref(), "width {cols}");
            assert_eq!(
                projection.row_wrapped(),
                terminal.get_visible_row_wrapped(),
                "width {cols}"
            );
            for row in 0..projection.cells().len() {
                for col in 0..projection.cells()[row].len() {
                    let view = super::ViewportCell { row, col };
                    if let Some(origin) = projection.view_to_raw(view) {
                        assert_eq!(projection.raw_to_view(origin), Some(view), "width {cols}");
                    }
                }
            }

            if cols >= 3 {
                let body = projection
                    .raw_to_view(super::RawCellOrigin {
                        row: first_id,
                        col: 1,
                    })
                    .expect("wide body visible");
                let continuation = projection
                    .raw_to_view(super::RawCellOrigin {
                        row: first_id,
                        col: 2,
                    })
                    .expect("wide continuation visible");
                assert_eq!(body.row, continuation.row, "width {cols}");
                assert_eq!(body.col + 1, continuation.col, "width {cols}");
                assert_eq!(
                    projection.view_to_raw(continuation),
                    Some(super::RawCellOrigin {
                        row: first_id,
                        col: 2,
                    }),
                    "continuation keeps its own raw column at width {cols}"
                );
            }

            if cols == 3 {
                assert_eq!(
                    projection.view_to_raw(super::ViewportCell { row: 1, col: 2 }),
                    None,
                    "reflow padding is structural"
                );
            }
        }
    }

    #[test]
    fn projected_row_bounds_cover_multi_source_rows_and_empty_rows() {
        let mut terminal = TerminalState::new(6, 4);
        let mut suffix = vec![TerminalCell::default(); 6];
        suffix[0].character = 'A';
        suffix[1].character = 'a';
        let suffix = ScrollbackLine::compress_frost_legacy(&suffix, true);
        let suffix_id = suffix.raw_row_id();
        let mut prefix = vec![TerminalCell::default(); 6];
        prefix[0].character = 'B';
        prefix[1].character = 'b';
        let prefix = ScrollbackLine::compress_frost_legacy(&prefix, false);
        let prefix_id = prefix.raw_row_id();
        let empty = ScrollbackLine::compress_frost_legacy(&[TerminalCell::default(); 6], false);
        let empty_id = empty.raw_row_id();
        terminal.push_scrollback_compressed(suffix);
        terminal.push_scrollback_compressed(prefix);
        terminal.push_scrollback_compressed(empty);
        terminal.set_scroll_offset(terminal.scrollback.len());

        let projection = terminal.get_projected_viewport(true);
        assert_eq!(projection.raw_row_view_bounds(suffix_id), Some((0, 0)));
        assert_eq!(
            projection.raw_row_view_bounds(prefix_id),
            Some((0, 0)),
            "the later raw-row prefix sharing a display row must be indexed"
        );
        assert_eq!(projection.raw_row_view_bounds(empty_id), Some((1, 1)));
        assert_eq!(projection.view_row_absolute(1), Some(2));
        assert_eq!(
            projection.view_to_raw(super::ViewportCell { row: 1, col: 0 }),
            None,
            "empty-row ownership must not invent a selectable cell origin"
        );
        assert_eq!(
            projection.view_to_raw(super::ViewportCell { row: 0, col: 4 }),
            None,
            "display padding must remain origin-free"
        );
    }

    #[test]
    fn scrolled_projection_decodes_each_source_line_once_and_cache_hits_decode_none() {
        let mut terminal = TerminalState::new(4, 3);
        for ch in ['A', 'B', 'C', 'D'] {
            let mut cells = vec![TerminalCell::default(); 4];
            cells[0].character = ch;
            terminal
                .push_scrollback_compressed(ScrollbackLine::compress_frost_legacy(&cells, false));
        }
        terminal.set_scroll_offset(terminal.scrollback.len());

        super::PROJECTED_HISTORY_DECOMPRESS_COUNT.with(|count| count.set(0));
        let first = terminal.get_projected_viewport(true);
        let miss_decodes = super::PROJECTED_HISTORY_DECOMPRESS_COUNT.with(|count| count.get());
        assert_eq!(miss_decodes, terminal.scrollback.len());

        let cached = terminal.get_projected_viewport(true);
        let hit_decodes = super::PROJECTED_HISTORY_DECOMPRESS_COUNT.with(|count| count.get());
        assert!(std::sync::Arc::ptr_eq(&first, &cached));
        assert_eq!(hit_decodes, miss_decodes);

        let visible = terminal.get_visible_cells();
        let visible_decodes = super::PROJECTED_HISTORY_DECOMPRESS_COUNT.with(|count| count.get());
        assert!(std::sync::Arc::ptr_eq(&visible, &first.cells));
        assert_eq!(visible_decodes, miss_decodes);
    }

    #[test]
    fn projection_revisions_track_view_source_resize_and_alt_bypass() {
        let mut terminal = TerminalState::new(4, 2);
        terminal.vt.screen.grid[0][0].character = 'A';
        terminal.vt.screen.cursor_row = 1;
        terminal.process_batch(b"\n");

        let live = terminal.get_projected_viewport(true);
        assert_eq!(live.mode(), super::ProjectionMode::Identity);
        let bypass = terminal.get_projected_viewport(false);
        assert_eq!(bypass.mode(), super::ProjectionMode::Bypass);
        assert_ne!(live.view_revision(), bypass.view_revision());
        assert_ne!(live.key(), bypass.key());
        assert_eq!(live.cells(), bypass.cells());
        let identity_again = terminal.get_projected_viewport(true);
        assert_ne!(bypass.view_revision(), identity_again.view_revision());
        assert_eq!(live.key(), identity_again.key());
        terminal.set_scroll_offset(1);
        let scrolled = terminal.get_projected_viewport(true);
        assert_ne!(live.view_revision(), scrolled.view_revision());
        assert_eq!(live.key().source, scrolled.key().source);

        terminal.on_resize(6, 2);
        let resized = terminal.get_projected_viewport(true);
        assert_ne!(scrolled.view_revision(), resized.view_revision());
        assert_ne!(
            scrolled.key().source.row_identity,
            resized.key().source.row_identity
        );

        terminal.process_batch(b"\x1b[?1049h");
        let alternate = terminal.get_projected_viewport(true);
        assert!(alternate.is_identity());
        assert_eq!(alternate.mode(), super::ProjectionMode::Bypass);
        assert!(alternate.key().source.alternate_screen);
        assert_eq!(alternate.cells(), terminal.get_visible_cells().as_ref());
        assert_ne!(resized.view_revision(), alternate.view_revision());

        terminal.process_batch(b"\x1b[?1049l");
        let primary = terminal.get_projected_viewport(true);
        assert!(!primary.key().source.alternate_screen);
        assert!(primary.is_identity());
        assert_ne!(alternate.view_revision(), primary.view_revision());
    }

    #[test]
    fn selection_snapshot_passthrough_preserves_raw_storage_and_copy_bytes() {
        let mut legacy = TerminalState::new(12, 3);
        let mut projected = TerminalState::new(12, 3);
        legacy.process_batch(b"hello world");
        projected.process_batch(b"hello world");

        legacy.start_selection((0, 1));
        legacy.update_selection((0, 4));
        let snapshot = projected.get_projected_viewport(true);
        projected.start_selection_in_projection(&snapshot, (0, 1), super::SelectionMode::Normal);
        projected.update_selection_in_projection(&snapshot, (0, 4));
        assert_eq!(projected.selection, legacy.selection);
        assert_eq!(projected.copy_selection(), legacy.copy_selection());
        assert_eq!(
            projected.row_selection_cols_in_projection(&snapshot, 0),
            legacy.row_selection_cols(0)
        );

        legacy.select_word_at(0, 7);
        projected.select_word_in_projection(&snapshot, 0, 7);
        assert_eq!(projected.selection, legacy.selection);
        assert_eq!(projected.copy_selection(), legacy.copy_selection());

        legacy.extend_line_selection_to(2);
        projected.extend_line_selection_in_projection(&snapshot, 2);
        assert_eq!(projected.selection, legacy.selection);
        assert_eq!(projected.copy_selection(), legacy.copy_selection());
    }

    #[test]
    fn maximum_live_projection_origin_storage_scales_with_rows_not_cells() {
        let mut terminal = TerminalState::new(super::MAX_TERMINAL_COLS, super::MAX_TERMINAL_ROWS);
        let projection = terminal.get_projected_viewport(true);

        assert_eq!(projection.cells().len(), super::MAX_TERMINAL_ROWS);
        assert!(projection
            .cells()
            .iter()
            .all(|row| row.len() == super::MAX_TERMINAL_COLS));
        assert_eq!(projection.origin_span_count(), super::MAX_TERMINAL_ROWS);
        assert_eq!(projection.raw_span_index.len(), super::MAX_TERMINAL_ROWS);
        assert!(
            projection.origin_span_count() * 8
                < super::MAX_TERMINAL_COLS * super::MAX_TERMINAL_ROWS,
            "origin metadata must remain row/span proportional"
        );
    }

    #[test]
    fn resize_preserves_full_screen_scroll_region() {
        let mut terminal = TerminalState::new(4, 3);

        terminal.on_resize(4, 6);

        assert_eq!(terminal.vt.screen.scroll_region_top, 0);
        assert_eq!(terminal.vt.screen.scroll_region_bottom, 5);
    }

    #[test]
    fn height_shrink_keeps_the_saved_prompt_origin_on_its_live_row() {
        let mut terminal = TerminalState::new(12, 6);
        terminal.process_input(b"one\r\ntwo\r\noutput\r\n\x1b7prompt\r\ndraft\r\nstatus");
        terminal.on_resize(9, 4);
        assert_eq!(terminal.scrollback.len(), 2);

        terminal.process_input(b"\x1b8\x1b[Jrepaint");
        assert_eq!(terminal.vt.screen.grid[0][0].character, 'o');
        assert_eq!(terminal.vt.screen.grid[1][0].character, 'r');
        assert_eq!(terminal.vt.screen.grid[2][0].character, ' ');
    }

    #[test]
    fn decstbm_zero_bottom_defaults_to_full_screen() {
        let mut terminal = TerminalState::new(4, 4);

        terminal.process_input(b"\x1b[1;0r");

        assert_eq!(terminal.vt.screen.scroll_region_top, 0);
        assert_eq!(terminal.vt.screen.scroll_region_bottom, 3);
    }

    /// A repeat count is an attacker-controlled u16. Every one of these edits
    /// is idempotent past the size of the thing it edits, so an uncapped N is
    /// pure O(N · region · cols) work on the UI thread — one `\e[65535L` out of
    /// a binary file or a hostile stream used to be hundreds of millions of
    /// cell copies. ember caps all six; these assert frost now does too.
    #[test]
    fn repeat_count_editors_are_capped_at_what_they_can_edit() {
        let mut terminal = TerminalState::new(80, 24);
        terminal.process_input(b"row-one\r\nrow-two\r\nrow-three");

        // Each of these would previously loop 65535 times.
        terminal.process_input(b"\x1b[H\x1b[65535L");
        terminal.process_input(b"\x1b[65535M");
        terminal.process_input(b"\x1b[65535S");
        terminal.process_input(b"\x1b[65535T");
        terminal.process_input(b"\x1b[65535@");
        terminal.process_input(b"\x1b[65535P");

        // The grid survives, blanked, with its geometry intact.
        assert_eq!(terminal.vt.screen.grid.rows(), 24);
        assert_eq!(terminal.vt.screen.grid.row_len(), 80);
    }

    /// The cap must not change what a reasonable count does.
    #[test]
    fn a_capped_editor_still_performs_the_edit_it_was_asked_for() {
        let mut terminal = TerminalState::new(10, 4);
        terminal.process_input(b"aaaa\r\nbbbb\r\ncccc");
        terminal.process_input(b"\x1b[H");

        terminal.process_input(b"\x1b[2L");

        // Two blank lines inserted at the top pushed the text down by two.
        let row2: String = (0..4)
            .map(|c| terminal.vt.screen.grid.get(2, c).character)
            .collect();
        assert_eq!(row2, "aaaa");
    }

    /// `CSI ? Pm r` is XTRESTORE, not DECSTBM. Executed as DECSTBM, restoring a
    /// mode number like 1049 clamps the region to the bottom row and every line
    /// feed then scrolls inside that single row.
    #[test]
    fn xtrestore_is_not_mistaken_for_decstbm() {
        let mut terminal = TerminalState::new(4, 4);
        terminal.process_input(b"\x1b[2;3H");
        let (row, col) = (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col);

        terminal.process_input(b"\x1b[?1049r");

        assert_eq!(terminal.vt.screen.scroll_region_top, 0);
        assert_eq!(terminal.vt.screen.scroll_region_bottom, 3);
        assert_eq!(
            (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col),
            (row, col)
        );
    }

    /// `CSI Pm $ r` is DECCARA — an intermediate byte rules DECSTBM out just as
    /// a private prefix does.
    #[test]
    fn deccara_is_not_mistaken_for_decstbm() {
        let mut terminal = TerminalState::new(4, 4);

        terminal.process_input(b"\x1b[1;1;2;2$r");

        assert_eq!(terminal.vt.screen.scroll_region_top, 0);
        assert_eq!(terminal.vt.screen.scroll_region_bottom, 3);
    }

    /// Setting DECOM homes to the top of the scroll region; resetting it homes
    /// to the absolute top-left. Without arms of its own the mode only ever
    /// recorded its bit, leaving the cursor where it stood.
    #[test]
    fn decom_homes_the_cursor_on_set_and_reset() {
        let mut terminal = TerminalState::new(8, 6);
        terminal.process_input(b"\x1b[2;5r");
        terminal.process_input(b"\x1b[4;4H");

        terminal.process_input(b"\x1b[?6h");
        assert_eq!(
            (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col),
            (1, 0)
        );

        terminal.process_input(b"\x1b[3;3H");
        terminal.process_input(b"\x1b[?6l");
        assert_eq!(
            (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col),
            (0, 0)
        );
    }

    /// Under DECOM, DECSTBM's home is the new region's top row, not row 0.
    #[test]
    fn decstbm_home_respects_origin_mode() {
        let mut terminal = TerminalState::new(8, 6);
        terminal.process_input(b"\x1b[?6h");

        terminal.process_input(b"\x1b[3;6r");

        assert_eq!(terminal.vt.screen.scroll_region_top, 2);
        assert_eq!(
            (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col),
            (2, 0)
        );
    }

    #[test]
    fn custom_tab_stops_survive_resize_and_ris_restores_frost_defaults() {
        let mut terminal = TerminalState::new(12, 4);
        assert!(!terminal.vt.screen.tab_stops[0]);
        terminal.process_input(b"\x1b[3g\x1b[5G\x1bH");
        terminal.on_resize(20, 4);

        terminal.process_input(b"\r\t");
        assert_eq!(terminal.vt.screen.cursor_col, 4);
        terminal.process_input(b"\x1b[I");
        assert_eq!(terminal.vt.screen.cursor_col, 16);
        terminal.process_input(b"\x1b[Z");
        assert_eq!(terminal.vt.screen.cursor_col, 4);

        terminal.process_input(b"\x1b[g\r\t");
        assert_eq!(terminal.vt.screen.cursor_col, 16);
        terminal.process_input(b"\x1bc\t");
        assert_eq!(terminal.vt.screen.cursor_col, 8);
        assert!(!terminal.vt.screen.tab_stops[0]);
    }

    #[test]
    fn codex_resume_style_output_populates_scrollback() {
        let mut terminal = TerminalState::new(8, 3);

        terminal.process_input(b"\x1b[?2026h\x1b[1;0r\x1b[1;1H");
        terminal.process_input(b"line-1\r\nline-2\r\nline-3\r\nline-4\r\nline-5\r\n");
        terminal.process_input(b"\x1b[?2026l");

        assert!(
            terminal.scrollback_len() >= 3,
            "expected resumed TUI output to enter scrollback"
        );

        terminal.scroll(2);
        let visible = terminal.get_visible_cells();
        let text: String = visible[0]
            .iter()
            .map(|cell| cell.character)
            .collect::<String>()
            .trim_end()
            .to_string();

        assert!(
            text.starts_with("line-"),
            "expected scrollback viewport to show historical output, got {text:?}"
        );
    }

    #[test]
    fn codex_synchronized_main_screen_history_reaches_above_last_page() {
        let mut terminal = TerminalState::new(16, 5);

        terminal.process_input(b"\x1b[?2026h\x1b[1;0r\x1b[1;1H");
        for i in 0..14 {
            terminal.process_input(format!("\x1b[;m\x1b[Kitem-{i:02}\r\n").as_bytes());
        }
        terminal.process_input(b"\x1b[r\x1b[1;1H\x1b[?2026l");

        assert!(
            terminal.scrollback_len() > terminal.vt.screen.grid.rows(),
            "expected main-screen synchronized output to retain more than one page"
        );

        terminal.set_scroll_offset(terminal.scrollback_len());
        let visible = terminal.get_visible_cells();
        let text = visible
            .iter()
            .flat_map(|row| {
                row.iter()
                    .map(|cell| cell.character)
                    .chain(std::iter::once('\n'))
            })
            .collect::<String>();

        assert!(
            text.contains("item-00"),
            "expected earliest synchronized output to remain reachable, got {text:?}"
        );
    }

    #[test]
    fn erase_saved_lines_at_the_bottom_still_clears_scrollback() {
        let mut terminal = TerminalState::new(8, 3);
        for index in 0..10 {
            terminal.process_input(format!("line-{index}\r\n").as_bytes());
        }
        assert!(terminal.scrollback_len() > 0);

        terminal.process_input(b"\x1b[3J");

        assert_eq!(
            terminal.scrollback_len(),
            0,
            "a purge requested at the live bottom is honored immediately"
        );
        assert_eq!(terminal.scroll_offset, 0);
    }

    #[test]
    fn erase_saved_lines_does_not_yank_a_reader_off_their_history() {
        let mut terminal = TerminalState::new(8, 3);
        for index in 0..10 {
            terminal.process_input(format!("line-{index}\r\n").as_bytes());
        }
        let history = terminal.scrollback_len();
        terminal.scroll(4);
        let reading_at = terminal.scroll_offset;
        assert_eq!(reading_at, 4, "the primary-screen reader is in scrollback");

        // codex-cli re-renders its transcript with exactly this pair.
        terminal.process_input(b"\x1b[H\x1b[3J");

        assert_eq!(
            terminal.scrollback_len(),
            history,
            "history a user is reading must survive the app's purge"
        );
        assert_eq!(
            terminal.scroll_offset, reading_at,
            "the viewport must not be snapped to the live bottom mid-read"
        );
    }

    #[test]
    fn deferred_purge_retires_exactly_the_pre_purge_prefix() {
        let mut terminal = TerminalState::new(8, 3);
        for index in 0..10 {
            terminal.process_input(format!("old-{index}\r\n").as_bytes());
        }
        terminal.scroll(4);
        let erased = terminal.scrollback_len();
        assert!(erased > 0, "fixture must have saved lines to erase");

        terminal.process_input(b"\x1b[3J");
        assert_eq!(terminal.scrollback_len(), erased, "the purge is deferred");

        // Rows the app repaints after the purge are new history, not erased.
        for index in 0..6 {
            terminal.process_input(format!("new-{index}\r\n").as_bytes());
        }
        let before_settling = terminal.scrollback_len();

        terminal.scroll_to_bottom();

        assert_eq!(
            terminal.scrollback_len(),
            before_settling - erased,
            "settling retires the erased prefix, and only that prefix"
        );
        assert_eq!(terminal.scroll_offset, 0);
        let survivors: Vec<String> = terminal
            .scrollback
            .iter()
            .map(|line| {
                line.decompress()
                    .iter()
                    .map(|cell| cell.character)
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect();
        assert!(
            !survivors.contains(&"old-0".to_string()),
            "the oldest erased row must be gone once the reader returns, got {survivors:?}"
        );
    }

    #[test]
    fn deferred_purge_never_outlives_the_rows_the_cap_already_trimmed() {
        let mut terminal = TerminalState::new(8, 3);
        terminal.set_max_scrollback(6);
        for index in 0..10 {
            terminal.process_input(format!("old-{index}\r\n").as_bytes());
        }
        terminal.scroll(3);
        terminal.process_input(b"\x1b[3J");

        // The cap evicts the deferred rows itself while the reader stays put.
        for index in 0..6 {
            terminal.process_input(format!("new-{index}\r\n").as_bytes());
        }
        assert_eq!(
            terminal.pending_saved_line_purge, 0,
            "rows the cap already dropped must stop counting toward the purge"
        );
        let before_settling = terminal.scrollback_len();

        terminal.scroll_to_bottom();

        assert_eq!(
            terminal.scrollback_len(),
            before_settling,
            "a purge whose rows the cap already evicted must not take live rows too"
        );
    }

    #[test]
    fn synchronized_primary_screen_redraws_do_not_fill_scrollback() {
        let mut terminal = TerminalState::new(24, 4);

        for seconds in 1..=3 {
            terminal.process_input(b"\x1b[?2026h\x1b[1;1H\x1b[2J");
            terminal.process_input(b">_ OpenAI Codex\r\n");
            terminal.process_input(format!("Booting MCP server ({seconds}s)").as_bytes());
            terminal.process_input(b"\x1b[?2026l");
        }

        assert_eq!(
            terminal.scrollback_len(),
            0,
            "primary-screen synchronized redraws should not be recorded as history"
        );
    }

    #[test]
    fn top_margin_scroll_region_pushes_scrolled_lines_to_scrollback() {
        let mut terminal = TerminalState::new(24, 6);

        terminal.process_input(b"\x1b[1;4r\x1b[1;1H");
        terminal.process_input(b"hist-1\r\nhist-2\r\nhist-3\r\nhist-4\r\nhist-5\r\n");
        terminal.process_input(b"\x1b[r\x1b[5;1Hprompt\r\nstatus");

        let history: Vec<String> = terminal
            .scrollback
            .iter()
            .map(|line| {
                line.decompress()
                    .iter()
                    .map(|cell| cell.character)
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect();

        assert_eq!(
            history,
            ["hist-1", "hist-2"],
            "expected lines scrolled off a top-anchored region to remain scrollable"
        );

        assert_eq!(terminal.vt.screen.grid[4][0].character, 'p');
        assert_eq!(terminal.vt.screen.grid[5][0].character, 's');
    }

    #[test]
    fn synchronized_primary_screen_entry_preserves_existing_history() {
        let mut terminal = TerminalState::new(24, 4);

        terminal.process_input(b"previous log\r\nshell prompt");
        terminal.process_input(b"\x1b[?2026h\x1b[1;1H\x1b[2J");
        terminal.process_input(b">_ OpenAI Codex\r\nBooting MCP server");
        terminal.process_input(b"\x1b[?2026l");
        terminal.process_input(b"\x1b[?2026h\x1b[1;1H\x1b[2J");
        terminal.process_input(b">_ OpenAI Codex\r\nBooting MCP server");
        terminal.process_input(b"\x1b[?2026l");

        assert_eq!(terminal.scrollback_len(), 2);
        let history: Vec<String> = terminal
            .scrollback
            .iter()
            .map(|line| {
                line.decompress()
                    .iter()
                    .map(|cell| cell.character)
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect();

        assert_eq!(history, ["previous log", "shell prompt"]);
    }

    #[test]
    fn synchronized_alt_screen_snapshots_are_not_a_live_host_viewport() {
        let mut terminal = TerminalState::new(12, 3);

        terminal.process_input(b"\x1b[?1049h");
        assert!(terminal.is_alt_buffer_active());

        terminal.process_input(b"\x1b[?2026h\x1b[1;1H");
        terminal.process_input(b"first page\r\nalpha\r\nomega");
        terminal.process_input(b"\x1b[?2026l");
        terminal.process_input(b"\x1b[?2026h\x1b[1;1H");
        terminal.process_input(b"second page\r\nbeta\r\ndone ");
        terminal.process_input(b"\x1b[?2026l");

        // Non-CLI legacy snapshots still supersede one another, but they never
        // expose primary scrollback while the alternate app owns the screen.
        assert_eq!(
            terminal.scrollback_len(),
            3,
            "expected exactly one synchronized alt-screen snapshot in scrollback"
        );

        terminal.scroll(3);
        assert_eq!(terminal.scroll_offset, 0);
        assert_eq!(
            terminal.get_projected_viewport(false).max_scroll_offset(),
            0
        );
        let visible = terminal.get_visible_cells();
        let text = visible
            .iter()
            .flat_map(|row| {
                row.iter()
                    .map(|cell| cell.character)
                    .chain(std::iter::once('\n'))
            })
            .collect::<String>();

        assert!(
            text.contains("second page"),
            "expected the newest archived synchronized screen, got {text:?}"
        );
    }

    #[test]
    fn synchronized_alt_screen_redraw_rebases_live_selection() {
        let mut terminal = TerminalState::new(12, 3);
        terminal.process_input(b"\x1b[?1049h");
        terminal.process_input(b"\x1b[?2026h\x1b[1;1Hfirst\r\nsecond\x1b[?2026l");

        terminal.start_selection((0, 0));
        terminal.update_selection((0, 4));
        let old_base = terminal.scrollback_len();
        assert_eq!(terminal.selection.unwrap().anchor.0, old_base);

        terminal.process_input(b"\x1b[?2026h\x1b[1;1Hfresh\r\nsecond\r\nthird\x1b[?2026l");

        let new_base = terminal.scrollback_len();
        assert_ne!(new_base, old_base);
        assert_eq!(terminal.selection.unwrap().anchor.0, new_base);
        assert_eq!(terminal.row_selection_cols(0), Some((0, 4)));
        assert_eq!(terminal.copy_selection().as_deref(), Some("fresh"));
    }

    #[test]
    fn animated_alt_screen_frames_do_not_grow_scrollback() {
        let mut terminal = TerminalState::new(16, 3);
        terminal.process_input(b"\x1b[?1049h");

        for frame in 0..200 {
            terminal.process_input(b"\x1b[?2026h\x1b[1;1H");
            terminal.process_input(
                format!("working {frame:03}\r\nrow-a {frame:03}\r\nrow-b {frame:03}").as_bytes(),
            );
            terminal.process_input(b"\x1b[?2026l");
        }

        assert_eq!(
            terminal.scrollback_len(),
            3,
            "an animated TUI must not append one screen per repaint"
        );
    }

    #[test]
    fn alt_screen_frames_that_clear_every_repaint_do_not_grow_scrollback() {
        let mut terminal = TerminalState::new(16, 3);
        terminal.process_input(b"\x1b[?1049h");

        for frame in 0..200 {
            terminal.process_input(b"\x1b[?2026h\x1b[H\x1b[2J\x1b[1;1H");
            terminal.process_input(
                format!("working {frame:03}\r\nrow-a {frame:03}\r\nrow-b {frame:03}").as_bytes(),
            );
            terminal.process_input(b"\x1b[?2026l");
        }

        assert_eq!(
            terminal.scrollback_len(),
            3,
            "an erase inside the alternate screen is a repaint, not new history"
        );
    }

    #[test]
    fn alt_screen_frames_never_borrow_a_primary_history_viewport() {
        let mut terminal = TerminalState::new(16, 3);
        for index in 0..12 {
            terminal.process_input(format!("hist-{index}\r\n").as_bytes());
        }
        terminal.process_input(b"\x1b[?1049h");
        terminal.process_input(b"\x1b[?2026h\x1b[1;1Hframe zero\x1b[?2026l");

        terminal.scroll(4);
        let reading_at = terminal.scroll_offset;
        let history = terminal.scrollback_len();
        assert_eq!(reading_at, 0, "the alternate app owns its live grid");

        for frame in 1..50 {
            terminal.process_input(b"\x1b[?2026h\x1b[1;1H");
            terminal.process_input(format!("frame {frame:03}").as_bytes());
            terminal.process_input(b"\x1b[?2026l");
        }

        assert_eq!(
            terminal.scrollback_len(),
            history,
            "frames still on screen must not be appended under a reader"
        );
        assert_eq!(
            terminal.scroll_offset, reading_at,
            "ALT must not acquire a primary history offset"
        );
        let view = terminal.get_projected_viewport(false);
        assert_eq!(view.max_scroll_offset(), 0);
        assert!(view.cells()[0]
            .iter()
            .map(|cell| cell.character)
            .collect::<String>()
            .starts_with("frame 049"));
    }

    #[test]
    fn alt_navigation_attempts_do_not_strand_extra_snapshots() {
        let mut terminal = TerminalState::new(16, 3);
        for index in 0..12 {
            terminal.process_input(format!("hist-{index}\r\n").as_bytes());
        }
        terminal.process_input(b"\x1b[?1049h");
        terminal.process_input(b"\x1b[?2026h\x1b[1;1Hframe zero\x1b[?2026l");
        let settled = terminal.scrollback_len();

        // Host scroll attempts remain local no-ops while ALT owns the screen.
        for cycle in 0..5 {
            terminal.scroll(4);
            terminal.process_input(b"\x1b[?2026h\x1b[1;1H");
            terminal.process_input(format!("away {cycle}").as_bytes());
            terminal.process_input(b"\x1b[?2026l");
            terminal.scroll_to_bottom();
            terminal.process_input(b"\x1b[?2026h\x1b[1;1H");
            terminal.process_input(format!("back {cycle}").as_bytes());
            terminal.process_input(b"\x1b[?2026l");
        }

        assert_eq!(
            terminal.scrollback_len(),
            settled,
            "each read-and-return must not strand another snapshot in history"
        );
    }

    #[test]
    fn alt_screen_content_that_scrolls_off_the_top_is_still_kept() {
        let mut terminal = TerminalState::new(16, 3);
        terminal.process_input(b"\x1b[?1049h");

        // A transcript-style TUI: each frame pushes a line off the screen top.
        for index in 0..8 {
            terminal.process_input(b"\x1b[?2026h");
            terminal.process_input(format!("scrolled-{index}\r\n").as_bytes());
            terminal.process_input(b"\x1b[?2026l");
        }

        let history: Vec<String> = terminal
            .scrollback
            .iter()
            .map(|line| {
                line.decompress()
                    .iter()
                    .map(|cell| cell.character)
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect();
        assert!(
            history.iter().any(|row| row == "scrolled-0"),
            "rows the app scrolled off the alternate screen stay scrollable, got {history:?}"
        );
    }

    #[test]
    fn utf8_cjk_input_stores_wide_cells() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input("中文".as_bytes());

        assert_eq!(terminal.vt.screen.grid[0][0].character, '中');
        assert!(terminal.vt.screen.grid[0][0].flags.wide());
        assert!(terminal.vt.screen.grid[0][1].flags.wide_continuation());
        assert_eq!(terminal.vt.screen.grid[0][2].character, '文');
        assert!(terminal.vt.screen.grid[0][2].flags.wide());
        assert!(terminal.vt.screen.grid[0][3].flags.wide_continuation());
        assert_eq!(terminal.vt.screen.cursor_col, 4);
    }

    #[test]
    fn width_three_print_and_repeat_keep_the_legacy_cells_and_archived_identity() {
        let mut terminal = TerminalState::new(8, 2);
        let row_id = terminal.vt.screen.grid.raw_row_id(0).unwrap();
        terminal.process_input("abcdef\r\u{17d8}".as_bytes());
        assert_eq!(terminal.get_cursor_pos(), (0, 3));
        terminal.process_input(b"\x1b[b");
        assert_eq!(terminal.get_cursor_pos(), (0, 6));

        let printed: Vec<_> = (0..6)
            .map(|col| *terminal.vt.screen.grid.get(0, col))
            .collect();
        assert_eq!(
            printed
                .iter()
                .map(|cell| cell.character)
                .collect::<String>(),
            "\u{17d8}bc\u{17d8}ef",
        );
        assert!(printed
            .iter()
            .all(|cell| !cell.flags.wide() && !cell.flags.wide_continuation()));

        terminal.process_input(b"\r\n\r\n");
        let archived = terminal.scrollback.front().unwrap();
        assert_eq!(archived.raw_row_id(), row_id);
        assert_eq!(&archived.decompress()[..6], printed.as_slice());
    }

    #[test]
    fn malformed_utf8_bytes_emit_replacement_character() {
        let mut terminal = TerminalState::new(20, 2);

        // Invalid lead byte (0xFF) and orphan continuation byte (0x80):
        // one U+FFFD each.
        terminal.process_input(b"\xff\x80");
        assert_eq!(terminal.vt.screen.grid[0][0].character, '\u{FFFD}');
        assert_eq!(terminal.vt.screen.grid[0][1].character, '\u{FFFD}');
        assert_eq!(terminal.vt.screen.cursor_col, 2);
    }

    #[test]
    fn malformed_utf8_sequence_emits_replacement_without_swallowing_text() {
        let mut terminal = TerminalState::new(20, 2);

        // Lead byte directly followed by ASCII: U+FFFD for the lead byte,
        // then the ASCII byte is printed normally.
        terminal.process_input(b"\xc3A");
        assert_eq!(terminal.vt.screen.grid[0][0].character, '\u{FFFD}');
        assert_eq!(terminal.vt.screen.grid[0][1].character, 'A');

        // Full length but invalid content (overlong encoding): a single
        // U+FFFD for the whole sequence.
        terminal.process_input(b"\xe0\x80\x80");
        assert_eq!(terminal.vt.screen.grid[0][2].character, '\u{FFFD}');

        // Encoded surrogate half: likewise a single U+FFFD.
        terminal.process_input(b"\xed\xa0\x80");
        assert_eq!(terminal.vt.screen.grid[0][3].character, '\u{FFFD}');
        assert_eq!(terminal.vt.screen.cursor_col, 4);
    }

    #[test]
    fn truncated_utf8_sequence_across_reads_emits_one_replacement() {
        let mut terminal = TerminalState::new(20, 2);

        // A valid sequence split across reads still decodes.
        terminal.process_input(b"\xe4\xb8");
        terminal.process_input(b"\xad");
        assert_eq!(terminal.vt.screen.grid[0][0].character, '中');

        // A pending sequence abandoned by the next read emits a single
        // U+FFFD (not one per buffered byte), and the buffered bytes can no
        // longer combine with a later continuation byte into a spurious char.
        terminal.process_input(b"\xe4\xb8");
        terminal.process_input(b"X\xa9");
        assert_eq!(terminal.vt.screen.grid[0][2].character, '\u{FFFD}');
        assert_eq!(terminal.vt.screen.grid[0][3].character, 'X');
        assert_eq!(terminal.vt.screen.grid[0][4].character, '\u{FFFD}');
        assert_eq!(terminal.vt.screen.cursor_col, 5);
    }

    #[test]
    fn osc52_set_accepts_payload_at_the_100kib_boundary() {
        use base64::Engine as _;
        let mut terminal = TerminalState::new(8, 2);

        let payload = base64::engine::general_purpose::STANDARD.encode("x".repeat(100 * 1024));
        terminal.process_input(format!("\x1b]52;c;{payload}\x07").as_bytes());
        assert_eq!(
            terminal.take_osc52_clipboard_set().map(|text| text.len()),
            Some(100 * 1024)
        );
    }

    #[test]
    fn osc52_set_rejects_payload_above_the_100kib_cap() {
        use base64::Engine as _;
        let mut terminal = TerminalState::new(8, 2);

        // 100 KiB + 1 passes the encoded-length pre-check (its base64 size
        // matches the boundary payload) but exceeds the decoded cap.
        let payload = base64::engine::general_purpose::STANDARD.encode("x".repeat(100 * 1024 + 1));
        terminal.process_input(format!("\x1b]52;c;{payload}\x07").as_bytes());
        assert_eq!(terminal.take_osc52_clipboard_set(), None);
    }

    #[test]
    fn osc52_set_rejects_visual_spoofing_and_odd_controls() {
        use base64::Engine as _;
        let mut terminal = TerminalState::new(8, 2);
        let encode = |text: &str| base64::engine::general_purpose::STANDARD.encode(text);

        terminal.process_input(format!("\x1b]52;c;{}\x07", encode("line\nbreak")).as_bytes());
        assert_eq!(
            terminal.take_osc52_clipboard_set().as_deref(),
            Some("line\nbreak")
        );

        terminal.process_input(format!("\x1b]52;c;{}\x07", encode("ok\u{202e}hidden")).as_bytes());
        assert_eq!(terminal.take_osc52_clipboard_set(), None);

        terminal.process_input(format!("\x1b]52;c;{}\x07", encode("ok\u{1b}hidden")).as_bytes());
        assert_eq!(terminal.take_osc52_clipboard_set(), None);
    }

    #[test]
    fn osc52_set_rejects_oversized_base64_before_decoding() {
        use base64::Engine as _;
        let mut terminal = TerminalState::new(8, 2);

        // Encoded length beyond the pre-check limit: rejected without
        // decoding, leaving no pending clipboard write.
        let payload = base64::engine::general_purpose::STANDARD.encode("x".repeat(200 * 1024));
        terminal.process_input(format!("\x1b]52;c;{payload}\x07").as_bytes());
        assert_eq!(terminal.take_osc52_clipboard_set(), None);

        // Ordinary small writes and the query path are unaffected by the cap.
        let small = base64::engine::general_purpose::STANDARD.encode("hello");
        terminal.process_input(format!("\x1b]52;c;{small}\x07").as_bytes());
        assert_eq!(
            terminal.take_osc52_clipboard_set().as_deref(),
            Some("hello")
        );

        terminal.process_input(b"\x1b]52;c;?\x07");
        assert_eq!(
            terminal.take_osc52_clipboard_query(),
            Some(b"\x07".as_slice())
        );

        terminal.process_input(b"\x1b]52;c;?\x07\x1b]52;c;?\x1b\\");
        assert_eq!(
            terminal.take_osc52_clipboard_query(),
            Some(b"\x07".as_slice())
        );
        assert_eq!(
            terminal.take_osc52_clipboard_query(),
            Some(b"\x1b\\".as_slice())
        );
        assert_eq!(terminal.take_osc52_clipboard_query(), None);

        terminal.process_input(b"\x1b]52;c;?\x07".repeat(10).as_slice());
        assert_eq!(
            std::iter::from_fn(|| terminal.take_osc52_clipboard_query()).count(),
            8
        );
    }

    #[test]
    fn ascii_fast_path_clears_overwritten_wide_cell_partners() {
        let mut terminal = TerminalState::new(8, 2);
        terminal.process_input("中文".as_bytes());

        // Overwrite only the continuation half of the first glyph.
        terminal.process_input(b"\x1b[1;2HA");
        assert_eq!(terminal.vt.screen.grid[0][0].character, ' ');
        assert!(!terminal.vt.screen.grid[0][0].flags.wide());
        assert_eq!(terminal.vt.screen.grid[0][1].character, 'A');
        assert!(!terminal.vt.screen.grid[0][1].flags.wide_continuation());

        // Overwrite only the body half of the second glyph.
        terminal.process_input(b"\x1b[1;3HB");
        assert_eq!(terminal.vt.screen.grid[0][2].character, 'B');
        assert!(!terminal.vt.screen.grid[0][2].flags.wide());
        assert_eq!(terminal.vt.screen.grid[0][3].character, ' ');
        assert!(!terminal.vt.screen.grid[0][3].flags.wide_continuation());
    }

    #[test]
    fn linefeed_at_bottom_pushes_to_scrollback_for_full_screen_region() {
        let mut terminal = TerminalState::new(4, 2);
        terminal.vt.screen.grid[0][0].character = 'A';
        terminal.vt.screen.grid[1][0].character = 'B';
        terminal.vt.screen.cursor_row = 1;
        terminal.vt.screen.cursor_col = 0;

        terminal.process_input(b"\n");

        assert_eq!(terminal.scrollback.len(), 1);
        assert_eq!(terminal.scrollback[0].decompress()[0].character, 'A');
        assert_eq!(terminal.vt.screen.grid[0][0].character, 'B');
        assert_eq!(terminal.vt.screen.grid[1][0].character, ' ');
    }

    #[test]
    fn visible_cells_keep_rectangular_shape_after_resize_with_scrollback() {
        let mut terminal = TerminalState::new(4, 2);
        terminal.vt.screen.grid.get_mut(0, 0).character = 'A';
        terminal.vt.screen.grid.get_mut(1, 0).character = 'B';
        terminal.vt.screen.cursor_row = 1;

        terminal.process_input(b"\n");
        terminal.on_resize(5, 2);
        terminal.scroll(1);

        let visible = terminal.get_visible_cells();

        assert_eq!(visible.len(), 2);
        assert!(visible.iter().all(|row| row.len() == 5));
        assert_eq!(visible[0][0].character, 'A');
        assert_eq!(visible[0][4].character, ' ');
    }

    #[test]
    fn reading_hold_pins_folded_live_edge_through_new_output() {
        let mut terminal = TerminalState::new(20, 4);
        for i in 0..5 {
            terminal.process_input(format!("\x1b]133;A\x07$ \x1b]133;B\x07cmd{i}\r\n\x1b]133;C\x07one\r\ntwo\r\n\x1b]133;D;0\x07").as_bytes());
        }
        let mut policy = super::ProjectionPolicy::new();
        policy.collapse(terminal.command_zones.front().unwrap().id);
        let mut state = super::ProjectionViewState::new();
        let before = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert_eq!(before.mode(), super::ProjectionMode::Transformed);
        assert_eq!(before.scroll_offset(), 0);
        let anchor = TerminalState::projected_top_anchor(&before);
        state.hold_reading_position(&before);
        terminal.process_input(b"new\r\nnew\r\nnew\r\nnew\r\n");
        let after = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert!(after.scroll_offset() > 0);
        assert_eq!(TerminalState::projected_top_anchor(&after), anchor);
    }

    #[test]
    fn reading_hold_pins_live_edge_until_explicit_go_live() {
        let mut terminal = TerminalState::new(20, 4);
        terminal.process_input(b"one\r\ntwo\r\nthree\r\n");
        let policy = super::ProjectionPolicy::new();
        let mut state = super::ProjectionViewState::new();
        let before = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert_eq!(before.scroll_offset(), 0);
        let anchor = TerminalState::projected_top_anchor(&before);
        state.hold_reading_position(&before);
        terminal.process_input(b"four\r\nfive\r\nsix\r\n");
        let after = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert!(after.scroll_offset() > 0);
        assert_eq!(TerminalState::projected_top_anchor(&after), anchor);
        terminal.process_input(b"seven\r\neight\r\n");
        let again = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert_eq!(TerminalState::projected_top_anchor(&again), anchor);
        state.scroll_to_bottom();
        terminal.scroll_to_bottom();
        let live = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert_eq!(live.scroll_offset(), 0);
    }

    #[test]
    fn resize_does_not_yank_scrolled_back_reader_to_live_bottom() {
        let mut terminal = TerminalState::new(8, 4);
        for row in 0..10 {
            terminal.process_input(format!("row-{row}\r\n").as_bytes());
        }
        terminal.scroll(3);

        let initial_offset = terminal.scroll_offset;
        let initial_start = terminal.viewport_absolute_start();
        let initial_top = terminal
            .raw_row_id_at_absolute(initial_start)
            .expect("top history row");
        assert!(initial_offset > 0);

        terminal.on_resize(10, 4);
        assert_eq!(terminal.scroll_offset, initial_offset);
        assert_eq!(terminal.viewport_absolute_start(), initial_start);
        assert_eq!(
            terminal.raw_row_id_at_absolute(initial_start),
            Some(initial_top)
        );

        // Shrinking the grid moves two rows into history. Its history push path
        // must increase the offset by the same amount so the visible anchor is
        // still the exact row the reader was looking at.
        terminal.on_resize(10, 2);
        assert_eq!(terminal.scroll_offset, initial_offset + 2);
        assert_eq!(terminal.viewport_absolute_start(), initial_start);
        assert_eq!(
            terminal.raw_row_id_at_absolute(initial_start),
            Some(initial_top)
        );
    }

    #[test]
    fn history_reflow_waits_until_scrolled_back_reader_returns_to_bottom() {
        let mut terminal = TerminalState::new(4, 2);
        for row in 0..6 {
            terminal.process_input(format!("{row}\r\n").as_bytes());
        }
        terminal.on_resize(7, 2);
        terminal.scroll(2);
        terminal.start_selection((0, 0));

        let history_len = terminal.scrollback_len();
        let offset = terminal.scroll_offset;
        let viewport_start = terminal.viewport_absolute_start();
        assert!(!terminal.normalize_scrollback_width());
        assert_eq!(terminal.scrollback_len(), history_len);
        assert_eq!(terminal.scroll_offset, offset);
        assert_eq!(terminal.viewport_absolute_start(), viewport_start);
        assert!(terminal.selection.is_some());
        assert!(terminal
            .scrollback
            .iter()
            .all(|line| line.decompress().len() == 4));

        terminal.scroll_to_bottom();
        assert!(terminal.normalize_scrollback_width());
        assert!(terminal
            .scrollback
            .iter()
            .all(|line| line.decompress().len() == 7));
    }

    #[test]
    fn history_reflow_padding_does_not_inherit_live_background() {
        let mut terminal = TerminalState::new(3, 2);
        terminal.vt.screen.grid[0][0].character = 'A';
        terminal.vt.screen.cursor_row = 1;
        terminal.process_input(b"\n");
        assert_eq!(terminal.scrollback.len(), 1);

        // A live red SGR background should affect newly erased screen cells, but
        // never synthetic padding added while old history is being reflowed.
        terminal.process_input(b"\x1b[41m");
        terminal.on_resize(5, 2);
        terminal.scroll(1);
        let visible = terminal.get_visible_cells();
        assert_eq!(visible[0][0].character, 'A');
        assert_eq!(visible[0][4].background, Color::Default);

        terminal.scroll_to_bottom();
        assert!(terminal.normalize_scrollback_width());
        let history = terminal.scrollback[0].decompress();
        assert_eq!(history.len(), 5);
        assert_eq!(history[4].background, Color::Default);
    }

    #[test]
    fn history_reflow_preserves_blocks_live_prompt_and_agent_correlation() {
        let mut terminal = TerminalState::new(24, 7);
        emit_zone(&mut terminal, 0);
        emit_zone(&mut terminal, 1);
        let ids: Vec<u64> = terminal.command_zones.iter().map(|zone| zone.id).collect();
        let captured_before = terminal.captured_output_bytes;
        assert!(terminal.scrollback_len() > 0);
        assert_eq!(terminal.take_completed_commands().len(), 2);

        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(terminal.agent_prompt_status(), AgentPromptStatus::Ready);
        terminal
            .arm_agent_execution(77, "echo live")
            .expect("trusted empty prompt");
        terminal.process_input(b"echo live\r\n\x1b]133;C;id=run-1\x07");
        let old_scrollback_len = terminal.scrollback_len();
        let old_running_start = terminal.running_zone_start().expect("running block");
        assert!(old_running_start >= old_scrollback_len);

        terminal.on_resize(11, 7);
        assert!(terminal.normalize_scrollback_width());

        assert_eq!(
            terminal
                .command_zones
                .iter()
                .map(|zone| zone.id)
                .collect::<Vec<_>>(),
            ids
        );
        assert_eq!(terminal.captured_output_bytes, captured_before);
        assert_eq!(
            terminal.zone_output_text(ids[0]).as_deref(),
            Some("out\nout\nout")
        );
        assert!(terminal.is_command_running());
        assert_eq!(
            terminal.running_zone_start(),
            Some(
                terminal
                    .scrollback_len()
                    .saturating_add(old_running_start - old_scrollback_len)
            )
        );

        terminal.process_input(b"done\r\n\x1b]133;D;0;id=run-1\x07");
        let completed = terminal.take_completed_commands();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].command, "echo live");
        assert_eq!(completed[0].agent_generation, Some(77));
        assert_eq!(
            terminal
                .command_zones
                .back()
                .and_then(|zone| zone.command.as_deref()),
            Some("echo live")
        );
    }

    #[test]
    fn history_reflow_defers_while_live_block_has_entered_scrollback() {
        let mut terminal = TerminalState::new(20, 4);
        emit_zone(&mut terminal, 0);
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07long job\r\n\x1b]133;C\x07one\r\ntwo\r\nthree\r\nfour\r\n",
        );
        let running_start = terminal.running_zone_start().expect("running block");
        let history_len = terminal.scrollback_len();
        assert!(running_start < history_len);
        let old_width = terminal
            .scrollback
            .front()
            .expect("history")
            .decompress()
            .len();

        terminal.on_resize(9, 4);
        assert!(!terminal.normalize_scrollback_width());

        assert_eq!(terminal.scrollback_len(), history_len);
        assert_eq!(terminal.running_zone_start(), Some(running_start));
        assert_eq!(
            terminal
                .scrollback
                .front()
                .expect("history")
                .decompress()
                .len(),
            old_width,
            "the unsafe reflow is deferred until the live lifecycle closes"
        );
        terminal.process_input(b"done\r\n\x1b]133;D;0\x07");
        assert!(!terminal.is_command_running());
        assert_eq!(
            terminal
                .command_zones
                .back()
                .and_then(|zone| zone.command.as_deref()),
            Some("long job")
        );
        assert!(terminal.normalize_scrollback_width());
        assert!(terminal
            .scrollback
            .iter()
            .all(|line| line.decompress().len() == 9));
    }

    #[test]
    fn resize_invalidates_live_visible_cells_cache() {
        let mut terminal = TerminalState::new(4, 2);
        let before = terminal.get_visible_cells();
        assert_eq!(before[0].len(), 4);

        terminal.on_resize(7, 3);
        let after = terminal.get_visible_cells();

        assert_eq!(after.len(), 3);
        assert!(after.iter().all(|row| row.len() == 7));
    }

    #[test]
    fn shrinking_grid_does_not_leave_orphaned_wide_cells() {
        let mut terminal = TerminalState::new(4, 2);
        terminal.process_input("中".as_bytes());

        terminal.on_resize(1, 2);

        assert_eq!(terminal.vt.screen.grid[0][0].character, ' ');
        assert!(!terminal.vt.screen.grid[0][0].flags.wide());
        assert!(!terminal.vt.screen.grid[0][0].flags.wide_continuation());
    }

    #[test]
    fn scrollback_reflow_keeps_wide_cell_pairs_on_one_row() {
        let mut cells = vec![TerminalCell::default(); 4];
        cells[0].character = 'A';
        cells[1].character = '中';
        cells[1].flags.set_wide(true);
        cells[2].flags.set_wide_continuation(true);
        cells[3].character = 'B';
        let source = vec![ScrollbackLine::compress_frost_legacy(&cells, false)];

        let reflowed = TerminalState::reflow_lines(&source, 2, &TerminalCell::default());
        let rows: Vec<_> = reflowed.iter().map(ScrollbackLine::decompress).collect();

        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0][0].character, 'A');
        assert_eq!(rows[1][0].character, '中');
        assert!(rows[1][0].flags.wide());
        assert!(rows[1][1].flags.wide_continuation());
        assert_eq!(rows[2][0].character, 'B');
        assert!(rows.iter().all(|row| !row[0].flags.wide_continuation()));
    }

    #[test]
    fn cursor_is_hidden_while_viewing_scrollback() {
        let mut terminal = TerminalState::new(4, 2);
        terminal.vt.screen.grid.get_mut(0, 0).character = 'A';
        terminal.vt.screen.grid.get_mut(1, 0).character = 'B';
        terminal.vt.screen.cursor_row = 1;

        terminal.process_input(b"\n");

        assert!(terminal.is_cursor_visible());

        terminal.scroll(1);

        assert!(!terminal.is_cursor_visible());
    }

    #[test]
    fn scroll_to_bottom_restores_live_cursor_visibility() {
        let mut terminal = TerminalState::new(4, 2);
        terminal.vt.screen.grid.get_mut(0, 0).character = 'A';
        terminal.vt.screen.grid.get_mut(1, 0).character = 'B';
        terminal.vt.screen.cursor_row = 1;

        terminal.process_input(b"\n");
        terminal.scroll(1);
        terminal.scroll_to_bottom();

        assert_eq!(terminal.scroll_offset, 0);
        assert!(terminal.is_cursor_visible());
    }

    #[test]
    fn sgr_39_and_49_restore_default_colors() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b[36;44mA\x1b[39;49mB");

        let first = &terminal.vt.screen.grid[0][0];
        let second = &terminal.vt.screen.grid[0][1];

        assert_eq!(first.foreground, Color::Cyan);
        assert_eq!(first.background, Color::Blue);
        assert_eq!(second.foreground, Color::Default);
        assert_eq!(second.background, Color::Default);
    }

    #[test]
    fn cleared_cells_keep_active_background() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b[44mAB\x1b[1;1H\x1b[K");

        assert_eq!(terminal.vt.screen.grid[0][0].background, Color::Blue);
        assert_eq!(terminal.vt.screen.grid[0][1].background, Color::Blue);
    }

    #[test]
    fn empty_sgr_sequence_resets_attributes() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b[7;36;44mA\x1b[mB");

        let first = &terminal.vt.screen.grid[0][0];
        let second = &terminal.vt.screen.grid[0][1];

        assert!(first.flags.inverse());
        assert_eq!(first.foreground, Color::Cyan);
        assert_eq!(first.background, Color::Blue);

        assert!(!second.flags.inverse());
        assert_eq!(second.foreground, Color::Default);
        assert_eq!(second.background, Color::Default);
    }

    #[test]
    fn split_truecolor_sequence_does_not_leak_text() {
        let mut terminal = TerminalState::new(32, 2);

        terminal.process_input(b"\x1b[38");
        terminal.process_input(b";2;81;175;239msrc");

        assert_eq!(terminal.vt.screen.grid[0][0].character, 's');
        assert_eq!(terminal.vt.screen.grid[0][1].character, 'r');
        assert_eq!(terminal.vt.screen.grid[0][2].character, 'c');
        assert_eq!(
            terminal.vt.screen.grid[0][0].foreground,
            Color::Rgb(81, 175, 239)
        );
    }

    #[test]
    fn csi_executes_embedded_crlf_and_continues_parsing() {
        let mut terminal = TerminalState::new(16, 3);

        // util-linux `more` can wrap Git's colored output in the middle of an
        // SGR parameter, producing this exact ESC [ 3 CR LF 3 m shape.
        terminal.process_input(b"A\x1b[3\r\n3mB\x1b[mC");

        assert!(terminal.vt.parser.snapshot().pending_escape.is_empty());
        assert_eq!(terminal.vt.screen.cursor_row, 1);
        assert_eq!(terminal.vt.screen.grid[1][0].character, 'B');
        assert_eq!(terminal.vt.screen.grid[1][0].foreground, Color::Yellow);
        assert_eq!(terminal.vt.screen.grid[1][1].character, 'C');
        assert_eq!(terminal.vt.screen.grid[1][1].foreground, Color::Default);
    }

    #[test]
    fn partial_csi_does_not_replay_embedded_linefeed_on_next_chunk() {
        let mut terminal = TerminalState::new(16, 4);

        terminal.process_input(b"\x1b[3\r\n");
        assert_eq!(terminal.vt.screen.cursor_row, 1);
        assert_eq!(terminal.vt.parser.snapshot().pending_escape, b"\x1b[3");

        terminal.process_input(b"3mX");

        assert!(terminal.vt.parser.snapshot().pending_escape.is_empty());
        assert_eq!(terminal.vt.screen.cursor_row, 1);
        assert_eq!(terminal.vt.screen.grid[1][0].character, 'X');
        assert_eq!(terminal.vt.screen.grid[1][0].foreground, Color::Yellow);
    }

    #[test]
    fn trailing_escape_is_buffered_until_next_chunk() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b");
        terminal.process_input(b"[31mX");

        assert_eq!(terminal.vt.screen.grid[0][0].character, 'X');
        assert_eq!(terminal.vt.screen.grid[0][0].foreground, Color::Red);
    }

    #[test]
    fn dec_special_graphics_charset_maps_line_drawing() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b(0qx\x0fA");

        assert_eq!(terminal.vt.screen.grid[0][0].character, '─');
        assert_eq!(terminal.vt.screen.grid[0][1].character, '│');
        assert_eq!(terminal.vt.screen.grid[0][2].character, 'A');
    }

    #[test]
    fn decscusr_with_intermediate_space_does_not_leak_text() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b[0 qX");

        assert_eq!(terminal.vt.screen.grid[0][0].character, 'X');
    }

    #[test]
    fn decscusr_uses_xterm_vte_cursor_shape_mapping() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b[2 q");
        assert_eq!(terminal.vt.screen.cursor_shape, CursorShape::Block);

        terminal.process_input(b"\x1b[3 q");
        assert_eq!(terminal.vt.screen.cursor_shape, CursorShape::Underline);
        terminal.process_input(b"\x1b[4 q");
        assert_eq!(terminal.vt.screen.cursor_shape, CursorShape::Underline);

        terminal.process_input(b"\x1b[5 q");
        assert_eq!(terminal.vt.screen.cursor_shape, CursorShape::Beam);
        terminal.process_input(b"\x1b[6 q");
        assert_eq!(terminal.vt.screen.cursor_shape, CursorShape::Beam);
    }

    #[test]
    fn private_csi_u_sequence_does_not_restore_cursor_or_leak() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"AB");
        terminal.process_input(b"\x1b[?4uC");

        assert_eq!(terminal.vt.screen.grid[0][0].character, 'A');
        assert_eq!(terminal.vt.screen.grid[0][1].character, 'B');
        assert_eq!(terminal.vt.screen.grid[0][2].character, 'C');
    }

    #[test]
    fn csi_with_gt_prefix_is_consumed_without_printing_parameters() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b[>4;1mZ");

        assert_eq!(terminal.vt.screen.grid[0][0].character, 'Z');
        assert_eq!(terminal.vt.screen.grid[0][1].character, ' ');
    }

    #[test]
    fn dcs_sequence_is_consumed_without_leaking_text() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1bP$q q\x1b\\X");

        assert_eq!(terminal.vt.screen.grid[0][0].character, 'X');
        assert_eq!(terminal.vt.screen.grid[0][1].character, ' ');
    }

    #[test]
    fn inline_media_split_osc_plays_gif_and_scrolls_at_the_bottom() {
        use std::time::{Duration, Instant};

        // Exact synthetic colors.gif from jterm_media at core 34ab04c.
        // Keep the wire payload independent of a sibling core checkout.
        let body = concat!(
            "R0lGODlhEAAQAPf/MQAA/v0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0A",
            "AP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0A",
            "AP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0A",
            "AP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0A",
            "AP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0A",
            "AP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0A",
            "AP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0A",
            "AP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0A",
            "AP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0A",
            "AP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0A",
            "AP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0A",
            "AP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0A",
            "AP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0A",
            "AP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAP0AAAD/ACH/C05FVFNDQVBFMi4wAwEA",
            "AAAh+QQFMgACACwAAAAAEAAQAIEAAP79AAAA/wD///8IHQADCBxIsKDBgwgTKlzIsKHDhxAjSpxI",
            "saLFgQEBACH5BAUyAP8ALAAAAAAQABAAAAgdAAEIHEiwoMGDCBMqXMiwocOHECNKnEixosWBAQEA",
            "Ow==",
        );
        let mut terminal = TerminalState::new(16, 4);
        terminal.process_input(b"\x1b[4;2H");
        let packet =
            format!("\x1b]1337;File=inline=1;width=4;height=2;preserveAspectRatio=0:{body}\x1b\\");
        for fragment in packet.as_bytes().chunks(7) {
            terminal.process_input(fragment);
        }
        let placed = terminal.kitty_graphics.get_placements();
        assert_eq!(placed.len(), 1);
        let p = &placed[0];
        assert_eq!((p.col, p.row, p.cols, p.rows), (1, 2, 4, 2));
        let image = terminal.kitty_graphics.get_image(p.image_id).unwrap();
        let playback = image.playback.as_ref().unwrap();
        let now = Instant::now();
        let first = playback.sample(now);
        let second = playback.sample(now + Duration::from_millis(500));
        assert_eq!((first.index, second.index), (0, 1));
        assert!(first.rgba[0] > 200 && second.rgba[2] > 200);
        assert_eq!(
            (terminal.vt.screen.cursor_col, terminal.vt.screen.cursor_row),
            (5, 3)
        );
        // The storage ID of an OSC placement is private. A later named
        // Kitty upload must leave the placement pointing at its animation.
        let id = p.image_id;
        let kitty = format!("\x1b_Ga=t,f=32,s=1,v=1,i={id};AQIDBA==\x1b\\");
        terminal.process_input(kitty.as_bytes());
        let moved = terminal.kitty_graphics.get_placements()[0].image_id;
        assert_ne!(moved, id);
        assert!(terminal
            .kitty_graphics
            .get_image(moved)
            .unwrap()
            .playback
            .is_some());
        assert!(terminal
            .kitty_graphics
            .get_image(id)
            .unwrap()
            .playback
            .is_none());
        terminal.process_input(b"X");
        assert_eq!(terminal.vt.screen.grid[3][5].character, 'X');
    }

    #[test]
    fn inline_media_stream_progress_keeps_placement_and_pending_wrap() {
        use base64::Engine;
        use std::io::Read;
        let packet = |sequence: u32, payload: &[u8]| {
            let mut data = jterm_engine::terminal::STREAM_MAGIC.to_vec();
            data.extend_from_slice(&1u64.to_be_bytes());
            data.extend_from_slice(&sequence.to_be_bytes());
            data.extend_from_slice(payload);
            let b64 = base64::engine::general_purpose::STANDARD.encode(&data);
            format!("\x1b]1337;File=inline=1;size={}:{b64}\x07", data.len())
        };
        let mut terminal = TerminalState::new(16, 4);
        terminal.process_input(packet(0, &[0, 8, 0, 8, 24, 0]).as_bytes());
        let placements = terminal.kitty_graphics.get_placements();
        assert_eq!(placements.len(), 1);
        let id = placements[0].image_id;
        let image = terminal.kitty_graphics.get_image(id).unwrap();
        let playback = image.playback.as_ref().unwrap();
        let mut stream = jterm_core::inline_media::take_stream_input(playback.raster()).unwrap();
        terminal.process_input(b"\x1b[3;16HX");
        assert!(terminal.vt.screen.pending_wrap);
        for part in [packet(1, b"first"), packet(2, b"second"), packet(3, b"")] {
            for fragment in part.as_bytes().chunks(5) {
                terminal.process_input(fragment);
            }
        }
        let mut read = Vec::new();
        stream.read_to_end(&mut read).unwrap();
        assert_eq!(read, b"firstsecond");
        let placements = terminal.kitty_graphics.get_placements();
        assert_eq!(placements.len(), 1);
        assert_eq!(placements[0].image_id, id);
        assert!(terminal.vt.screen.pending_wrap);
        terminal.process_input(b"Y");
        assert_eq!(terminal.vt.screen.grid[3][0].character, 'Y');
    }

    #[test]
    fn inline_media_rejects_downloads_and_corruption_without_cursor_or_grid_damage() {
        let mut terminal = TerminalState::new(16, 4);
        terminal
            .process_input(b"\x1b]1337;File=inline=0:AA==\x07\x1b]1337;File=inline=1:bogus!\x07X");
        assert_eq!(terminal.kitty_graphics.image_count(), 0);
        assert_eq!(terminal.vt.screen.grid[0][0].character, 'X');
        assert_eq!(terminal.vt.screen.cursor_col, 1);
    }

    #[test]
    fn standard_kitty_apc_reaches_graphics_state_without_leaking_text() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b_Gf=32,s=1,v=1,a=T,i=42;AQIDBA==\x1b\\X");

        let image = terminal.kitty_graphics.get_image(42).unwrap();
        assert_eq!((image.width, image.height), (1, 1));
        assert_eq!(image.data, [1, 2, 3, 4]);
        assert_eq!(terminal.kitty_graphics.get_placements().len(), 1);
        assert_eq!(terminal.vt.screen.grid[0][0].character, 'X');
        assert_eq!(terminal.vt.screen.grid[0][1].character, ' ');
    }

    #[test]
    fn kitty_graphics_does_not_route_dcs_sos_pm_or_non_g_apc() {
        // Only an APC whose payload starts with `G` is a graphics command. The
        // old `payload.contains("a=")` sniff handed an unrelated DCS — a
        // DECRQSS reply, a tmux passthrough — straight to the graphics state.
        let body = b"Ga=t,i=41,f=32,s=1,v=1;/wAA/w==";

        for introducer in *b"PX^" {
            let mut terminal = TerminalState::new(8, 2);
            let mut sequence = vec![0x1b, introducer];
            sequence.extend_from_slice(body);
            sequence.extend_from_slice(b"\x1b\\");

            terminal.process_input(&sequence);
            assert!(
                terminal.kitty_graphics.get_image(41).is_none(),
                "non-APC introducer {introducer:#x} was routed as Kitty graphics"
            );
            assert!(terminal.get_output().is_empty());
        }

        // An APC that is not a graphics command is ignored too.
        let mut terminal = TerminalState::new(8, 2);
        terminal.process_input(b"\x1b_a=t,i=41,f=32,s=1,v=1;/wAA/w==\x1b\\");
        assert!(terminal.kitty_graphics.get_image(41).is_none());
        assert!(terminal.get_output().is_empty());
    }

    #[test]
    fn kitty_graphics_answers_an_addressed_command_through_the_output_buffer() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b_Ga=q,i=31\x1b\\");

        assert_eq!(
            String::from_utf8(terminal.get_output()).unwrap(),
            "\x1b_Gi=31;OK\x1b\\"
        );
    }

    #[test]
    fn kitty_graphics_reports_an_unsupported_file_transport() {
        let mut terminal = TerminalState::new(8, 2);

        // t=f used to hand a base64-encoded *file path* to the image decoder and
        // fail silently; it is now a typed ENOTSUP the client can see.
        terminal.process_input(b"\x1b_Gf=32,t=f,s=1,v=1,a=T,i=32;L3RtcC9pbWFnZQ==\x1b\\");

        assert!(terminal.kitty_graphics.get_image(32).is_none());
        assert_eq!(
            String::from_utf8(terminal.get_output()).unwrap(),
            "\x1b_Gi=32;ENOTSUP:unsupported kitty graphics transport\x1b\\"
        );
    }

    #[test]
    fn kitty_placement_anchors_at_the_cursor_and_x_y_crop_the_source() {
        let mut terminal = TerminalState::new(8, 4);

        // Park the cursor at row 2, column 3, then transmit-and-display a 2x2
        // image cropped to its bottom-right pixel.
        terminal.process_input(b"\x1b[3;4H");
        terminal
            .process_input(b"\x1b_Gf=32,s=2,v=2,a=T,i=33,x=1,y=1;AAAA/wEAAP8AAQD/AQEA/w==\x1b\\");

        let placement = &terminal.kitty_graphics.get_placements()[0];
        assert_eq!((placement.col, placement.row), (3, 2));
        assert_eq!((placement.src_x, placement.src_y), (1, 1));
    }

    #[test]
    fn kitty_alternate_resize_keeps_images_on_their_rows_and_screen() {
        let mut terminal = TerminalState::new(12, 8);
        terminal.process_input(b"\x1b[2;4H\x1b_Gf=32,s=1,v=1,a=T,i=41,p=7;AQIDBA==\x1b\\");
        terminal
            .process_input(b"\x1b[?1049h\x1b[7;4H\x1b_Gf=32,s=1,v=1,a=T,i=41,p=7;BQYHCA==\x1b\\");
        let row = terminal.vt.screen.grid.row_ids()[6];
        let find = |terminal: &TerminalState, id, alternate| {
            terminal
                .kitty_graphics
                .placements_on(alternate)
                .find(|placement| placement.image_id == id)
                .and_then(|placement| terminal.kitty_placement_row(placement))
        };
        assert_eq!(find(&terminal, 41, false), None);
        assert_eq!(find(&terminal, 41, true), Some(6));
        assert_eq!(
            terminal.kitty_graphics.get_image_on(41, true).unwrap().data,
            [5, 6, 7, 8]
        );

        terminal.on_resize(12, 5);
        assert_eq!(terminal.vt.screen.grid.row_ids()[4], row);
        assert_eq!(find(&terminal, 41, true), Some(4));
        terminal.process_input(b"\x1b[5;12HAB");
        assert_eq!(find(&terminal, 41, true), Some(3));
        let archived = terminal.vt.screen.archive_frost_legacy_row(0);
        terminal.push_scrollback_compressed_with_options(archived, true);
        assert_eq!(find(&terminal, 41, true), Some(4));
        terminal.process_input(b"\x1b_Ga=d,d=I,i=41;\x1b\\\x1b[?1049l");
        assert_eq!(find(&terminal, 41, false), Some(2));
        assert_eq!(find(&terminal, 41, true), None);
        assert_eq!(
            terminal.kitty_graphics.get_image(41).unwrap().data,
            [1, 2, 3, 4]
        );
    }

    #[test]
    fn kitty_alt_resize_keeps_the_first_chunk_anchor_only_if_its_rows_survive() {
        for (first_row, expected_row) in [(1, None), (6, Some(3))] {
            let mut terminal = TerminalState::new(12, 8);
            let head =
                format!("\x1b[?1049h\x1b[{first_row};1H\x1b_Gf=32,s=1,v=1,a=T,i=43,m=1;AQID\x1b\\");
            terminal.process_input(head.as_bytes());
            terminal.process_input(b"\x1b[7;1H");
            terminal.on_resize(12, 5);
            terminal.process_input(b"\x1b_Gm=0;BA==\x1b\\");

            assert_eq!(
                terminal.kitty_graphics.get_image_on(43, true).unwrap().data,
                [1, 2, 3, 4]
            );
            let row = terminal
                .kitty_graphics
                .placements_on(true)
                .next()
                .and_then(|placement| terminal.kitty_placement_row(placement));
            assert_eq!(row, expected_row);
            terminal.on_resize(12, 8);
            let row = terminal
                .kitty_graphics
                .placements_on(true)
                .next()
                .and_then(|placement| terminal.kitty_placement_row(placement));
            assert_eq!(row, expected_row);
        }

        let mut terminal = TerminalState::new(12, 5);
        terminal
            .process_input(b"\x1b[?1049h\x1b[5;1H\x1b_Gf=32,s=1,v=1,a=T,i=44,r=2;AQIDBA==\x1b\\");
        terminal.on_resize(12, 8);
        assert!(!terminal.has_active_kitty_placements());
        assert!(terminal.kitty_graphics.get_image_on(44, true).is_some());
        terminal.process_input(b"\x1b_Ga=p,i=44,r=2;\x1b\\");
        assert!(terminal.has_active_kitty_placements());
    }

    #[test]
    fn ris_drops_an_unfinished_kitty_transfer() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b_Gf=32,s=1,v=1,a=t,i=34,m=1;AQID\x1b\\");
        terminal.process_input(b"\x1bc");
        let _ = terminal.get_output();
        terminal.process_input(b"\x1b_Gm=0;BA==\x1b\\");

        assert!(terminal.kitty_graphics.get_image(34).is_none());
    }

    #[test]
    fn fragmented_kitty_apc_advances_its_scan_cursor_and_stays_bounded() {
        let mut terminal = TerminalState::new(8, 2);
        terminal.process_input(b"\x1b_Gi=52,f=32,s=1,v=1;");
        assert_eq!(
            terminal.vt.parser.snapshot().pending_apc_scan_from,
            terminal
                .vt
                .parser
                .snapshot()
                .pending_apc
                .len()
                .saturating_sub(1)
        );

        for fragment in [
            b"AQ".as_slice(),
            b"ID".as_slice(),
            b"BA".as_slice(),
            b"==".as_slice(),
        ] {
            let old_len = terminal.vt.parser.snapshot().pending_apc.len();
            terminal.process_input(fragment);
            assert_eq!(
                terminal.vt.parser.snapshot().pending_apc.len(),
                old_len + fragment.len()
            );
            assert_eq!(
                terminal.vt.parser.snapshot().pending_apc_scan_from,
                terminal
                    .vt
                    .parser
                    .snapshot()
                    .pending_apc
                    .len()
                    .saturating_sub(1),
                "unterminated fragments must resume scanning at the previous tail"
            );
        }
        terminal.process_input(b"\x1b\\");
        assert!(terminal.vt.parser.snapshot().pending_apc.is_empty());
        assert!(terminal.kitty_graphics.get_image(52).is_some());
        let _ = terminal.get_output();

        // An oversized packet is rejected without reflecting a response and then
        // discarded through its ST — never buffered wholesale and never
        // parsed as ordinary input afterwards.
        let mut oversized = b"\x1b_Ga=p,i=53,q=0;".to_vec();
        oversized.resize(MAX_PENDING_ESCAPE + 3, b'A');
        terminal.process_input(&oversized);
        assert!(terminal.vt.parser.snapshot().pending_apc.is_empty());
        assert_eq!(
            terminal.vt.parser.pending_kind(),
            super::PendingKind::String(super::StringKind::Apc)
        );
        assert_eq!(terminal.vt.parser.rejected_count(), 1);
        assert!(terminal.get_output().is_empty());

        // Discard through ST without allocating the oversized packet, then
        // resume ordinary terminal parsing on the same input batch.
        terminal.process_input(b"\x1b\\Z");
        assert_eq!(terminal.vt.parser.pending_kind(), super::PendingKind::None);
        assert_eq!(terminal.vt.screen.grid[0][0].character, 'Z');

        // The bytes after ST belong to the normal stream, not the APC. Even
        // when they make the whole read exceed the cap, a packet whose
        // terminator is itself within the cap must be completed and the
        // remainder preserved.
        let mut near_limit = b"\x1b_Gi=55,f=32,s=1,v=1,q=2;".to_vec();
        near_limit.resize(MAX_PENDING_ESCAPE - 2, b'A');
        terminal.process_input(&near_limit);
        terminal.process_input(b"\x1b\\Y");
        assert_eq!(terminal.vt.parser.pending_kind(), super::PendingKind::None);
        assert!(terminal.vt.parser.snapshot().pending_apc.is_empty());
        assert_eq!(terminal.vt.screen.grid[0][1].character, 'Y');
    }

    #[test]
    fn a_kitty_apc_split_across_reads_is_never_dropped_wholesale() {
        // Regression coverage for the old behavior: a transfer larger than
        // the coalesced read size used to land in pending_escape, get cleared
        // at the 1 MiB cap, and have its base64 tail parsed as text.
        let payload = b"\x1b_Gf=32,s=1,v=1,a=t,i=56;AQIDBA==\x1b\\";
        for split_at in 1..payload.len() {
            let mut terminal = TerminalState::new(8, 2);
            terminal.process_input(&payload[..split_at]);
            assert!(
                terminal.kitty_graphics.get_image(56).is_none(),
                "incomplete APC was applied at split {split_at}"
            );
            terminal.process_input(&payload[split_at..]);
            assert!(
                terminal.kitty_graphics.get_image(56).is_some(),
                "APC was lost at input split {split_at}"
            );
            assert_eq!(
                terminal.vt.screen.grid[0][0].character, ' ',
                "APC bytes leaked onto the grid at split {split_at}"
            );
        }
    }

    #[test]
    fn fragmented_osc_advances_its_scan_cursor_and_sets_the_title() {
        let mut terminal = TerminalState::new(16, 2);
        terminal.process_input(b"\x1b]0;ti");
        assert_eq!(
            terminal.vt.parser.snapshot().pending_osc_scan_from,
            terminal
                .vt
                .parser
                .snapshot()
                .pending_osc
                .len()
                .saturating_sub(1)
        );

        for fragment in [b"tl".as_slice(), b"e-".as_slice(), b"x".as_slice()] {
            let old_len = terminal.vt.parser.snapshot().pending_osc.len();
            terminal.process_input(fragment);
            assert_eq!(
                terminal.vt.parser.snapshot().pending_osc.len(),
                old_len + fragment.len()
            );
            assert_eq!(
                terminal.vt.parser.snapshot().pending_osc_scan_from,
                terminal
                    .vt
                    .parser
                    .snapshot()
                    .pending_osc
                    .len()
                    .saturating_sub(1),
                "unterminated fragments must resume scanning at the previous tail"
            );
        }
        assert_eq!(terminal.titles.window_title, "");
        terminal.process_input(b"\x07Z");
        assert!(terminal.vt.parser.snapshot().pending_osc.is_empty());
        assert_eq!(terminal.titles.window_title, "title-x");
        // Bytes after the BEL are ordinary input again.
        assert_eq!(terminal.vt.screen.grid[0][0].character, 'Z');
    }

    #[test]
    fn fragmented_osc_st_terminator_straddles_the_read_boundary() {
        let mut terminal = TerminalState::new(16, 2);
        // The ESC introducing ST ends one read; the `\` opens the next.
        terminal.process_input(b"\x1b]2;win\x1b");
        assert_eq!(
            terminal.vt.parser.snapshot().pending_osc_scan_from,
            terminal
                .vt
                .parser
                .snapshot()
                .pending_osc
                .len()
                .saturating_sub(1)
        );
        terminal.process_input(b"\\Y");
        assert!(terminal.vt.parser.snapshot().pending_osc.is_empty());
        assert_eq!(terminal.titles.window_title, "win");
        assert_eq!(terminal.vt.screen.grid[0][0].character, 'Y');

        // A non-ST ESC abandons OSC and starts SOS here, even across reads.
        let mut terminal = TerminalState::new(16, 2);
        terminal.process_input(b"\x1b]0;a\x1b");
        terminal.process_input(b"Xb\x07");
        assert!(terminal.titles.window_title.is_empty());
        assert!(!terminal.vt.parser.snapshot().pending_string.is_empty());
        assert_eq!(terminal.vt.screen.grid[0][0].character, ' ');
    }

    #[test]
    fn an_osc_split_across_reads_is_never_dropped_wholesale() {
        // Same regression shape as the kitty APC split test: every split
        // point must deliver the title exactly once and leak nothing.
        for payload in [
            b"\x1b]0;split-title\x07".as_slice(),
            b"\x1b]0;split-title\x1b\\".as_slice(),
        ] {
            for split_at in 1..payload.len() {
                let mut terminal = TerminalState::new(16, 2);
                terminal.process_input(&payload[..split_at]);
                assert_eq!(
                    terminal.titles.window_title, "",
                    "incomplete OSC was applied at split {split_at}"
                );
                terminal.process_input(&payload[split_at..]);
                assert_eq!(
                    terminal.titles.window_title, "split-title",
                    "OSC was lost at input split {split_at}"
                );
                assert_eq!(
                    terminal.vt.screen.grid[0][0].character, ' ',
                    "OSC bytes leaked onto the grid at split {split_at}"
                );
            }
        }
    }

    #[test]
    fn oversized_osc_discards_through_terminator_without_title_or_grid_effects() {
        for split in [2, MAX_PENDING_ESCAPE, MAX_PENDING_ESCAPE + 8] {
            let mut terminal = TerminalState::new(64, 2);
            let mut packet = b"\x1b]0;never".to_vec();
            packet.resize(MAX_PENDING_ESCAPE + 8, b'A');
            packet.extend_from_slice(b"\x1b[2JSECRET\x07Z");
            terminal.process_input(&packet[..split]);
            terminal.process_input(&packet[split..]);
            assert_eq!(terminal.vt.parser.rejected_count(), 1);
            assert_eq!(terminal.vt.parser.retained_bytes(), 0);
            assert!(terminal.titles.window_title.is_empty());
            assert_eq!(terminal.vt.screen.grid[0][0].character, 'Z');
            assert!(terminal.get_output().is_empty());
        }
    }

    #[test]
    fn fragmented_dcs_streams_and_drops_its_payload() {
        let mut terminal = TerminalState::new(16, 2);
        terminal.process_input(b"\x1bP1$r");
        assert_eq!(
            terminal.vt.parser.snapshot().pending_string_scan_from,
            terminal
                .vt
                .parser
                .snapshot()
                .pending_string
                .len()
                .saturating_sub(1)
        );
        terminal.process_input(b"more-payload\x1b");
        terminal.process_input(b"\\Q");
        assert!(terminal.vt.parser.snapshot().pending_string.is_empty());
        // The DCS payload is dropped; only the byte after ST lands.
        assert_eq!(terminal.vt.screen.grid[0][0].character, 'Q');

        // SOS and PM share the DCS shape: ST-terminated, payload dropped.
        let mut terminal = TerminalState::new(16, 2);
        terminal.process_input(b"\x1bXsos-payload");
        terminal.process_input(b"\x1b\\");
        assert!(terminal.vt.parser.snapshot().pending_string.is_empty());
        terminal.process_input(b"\x1b^pm-payload\x1b");
        terminal.process_input(b"\\W");
        assert!(terminal.vt.parser.snapshot().pending_string.is_empty());
        assert_eq!(terminal.vt.screen.grid[0][0].character, 'W');

        // BEL does not terminate a DCS. Overflow stays opaque until ST.
        let mut terminal = TerminalState::new(64, 2);
        let mut oversized = b"\x1bPpayload-with-bel\x07".to_vec();
        oversized.resize(MAX_PENDING_ESCAPE + 8, b'A');
        terminal.process_input(&oversized);
        assert_eq!(terminal.vt.parser.rejected_count(), 1);
        terminal.process_input(b"SECRET\x07");
        assert_eq!(terminal.vt.screen.grid[0][0].character, ' ');
        terminal.process_input(b"\x1b\\S");
        assert_eq!(terminal.vt.parser.retained_bytes(), 0);
        assert_eq!(terminal.vt.screen.grid[0][0].character, 'S');
    }

    #[test]
    fn primary_and_secondary_device_attributes_are_reported() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b[c\x1b[>c");

        assert_eq!(
            String::from_utf8(terminal.get_output()).unwrap(),
            "\x1b[?65;1;9c\x1b[>1;7802;0c"
        );
    }

    #[test]
    fn xtversion_query_is_reported() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b[>0q");

        assert_eq!(
            String::from_utf8(terminal.get_output()).unwrap(),
            "\x1bP>|VTE(7802)\x1b\\"
        );
    }

    #[test]
    fn xtwinops_queries_are_reported() {
        let mut terminal = TerminalState::new(80, 24);
        terminal.set_viewport_pixel_size(640, 384);
        terminal.process_input(b"\x1b]0;demo\x1b\\");

        terminal.process_input(b"\x1b[11t\x1b[13t\x1b[14t\x1b[18t\x1b[19t\x1b[20t\x1b[21t");

        assert_eq!(
            String::from_utf8(terminal.get_output()).unwrap(),
            "\x1b[1t\x1b[3;0;0t\x1b[4;384;640t\x1b[8;24;80t\x1b[9;24;80t\x1b]Ldemo\x1b\\\x1b]ldemo\x1b\\"
        );
    }

    #[test]
    fn xtwinops_matches_frozen_frost_reply_order_at_every_split() {
        let input = b"\x1b]0;before\x07\x1b[22;1t\x1b[11t\x1b[?14t\x1b[14$t\
                      \x1b[8;40;120t\x1b[13t\x1b[14;999t\x1b[5n\x1b[16t\
                      \x1b]0;after\x07\x1b[23t\x1b[20t\x1b[18t\x1b[21t\x1b[19t";
        let expected = b"\x1b[1t\x1b[3;0;0t\x1b[4;67;75t\x1b[0n\x1b[6;13;9t\
                         \x1b]Lbefore\x1b\\\x1b[8;5;8t\x1b]lafter\x1b\\\x1b[9;5;8t";
        for split in 0..=input.len() {
            let mut terminal = TerminalState::new(8, 5);
            terminal.set_viewport_pixel_size(75, 67);
            terminal.process_input(&input[..split]);
            terminal.process_input(&input[split..]);
            assert_eq!(terminal.output_buffer.as_slice(), expected, "split {split}");
            assert_eq!(terminal.titles.icon_title, "before");
            assert_eq!(terminal.window_title(), "after");
            assert!(terminal.titles.title_stack.is_empty());
        }
    }

    #[test]
    fn jvide_tui_title_and_focus_survive_shell_handoff() {
        let mut terminal = TerminalState::new(40, 4);
        terminal.set_host_input_focused(true);
        // Replay Vim's paired saves and a :! command that changes OSC 2.
        terminal.process_input(b"\x1b]0;shell\x07\x1b[?1049h\x1b[22;2t\x1b[?1004h\x1b[22;2t");
        assert_eq!(terminal.get_output(), b"\x1b[I");
        let dirty = "\x1b]2;JVide [+] · 测试.rs\x07".as_bytes();
        for byte in dirty {
            terminal.process_input(std::slice::from_ref(byte));
        }
        assert_eq!(terminal.titles.window_title, "JVide [+] · 测试.rs");
        terminal.set_host_input_focused(false);
        terminal.process_input(b"\x1b[?1004l\x1b[23;2t\x1b[?1049l");
        assert_eq!(terminal.titles.window_title, "shell");
        terminal.process_input(b"\x1b]2;child\x07\x1b[?1049h\x1b[22;2t\x1b[?1004h");
        terminal.set_host_input_focused(true);
        terminal.process_input(dirty);
        assert_eq!(terminal.get_output(), b"\x1b[O\x1b[I");
        assert_eq!(terminal.titles.window_title, "JVide [+] · 测试.rs");
        terminal.process_input(b"\x1b[23;2t\x1b[?1004l\x1b[23;2t\x1b[?1049l");
        assert_eq!(terminal.titles.window_title, "shell");
        assert_eq!(terminal.titles.icon_title, "shell");
        assert!(terminal.titles.title_stack.is_empty());
        terminal.set_host_input_focused(false);
        assert!(terminal.get_output().is_empty());
    }

    #[test]
    fn shared_title_owner_preserves_frost_limits_rejection_and_ris_retention() {
        let mut t = TerminalState::new(6, 5);
        t.process_batch(format!("\x1b]0;{}\x07", "界".repeat(257)).as_bytes());
        assert_eq!(t.window_title().chars().count(), 256);
        assert_eq!(t.titles.icon_title, t.titles.window_title);
        t.process_batch(b"\x1b[22;0t");
        let saved = t.titles.clone();
        t.process_batch("\x1b]0;bad\u{fffd}\x07".as_bytes());
        assert_eq!(t.titles, saved);
        t.process_batch(b"\x1bc\x1b[!p");
        assert_eq!(t.titles, saved);
        t.process_batch(b"\x1b]0;changed\x07\x1b[23;0t");
        assert_eq!(t.window_title().chars().count(), 256);
        assert!(t.titles.title_stack.is_empty());
    }

    #[test]
    fn shared_title_owner_keeps_frost_outbound_filter_and_fixed_st() {
        let mut t = TerminalState::new(6, 5);
        // Title replies must not reuse the most recently observed OSC framing.
        t.process_batch(b"\x1b]0;accepted\x07");
        assert_eq!(t.osc_reply_terminator, b"\x07");
        assert_eq!(t.window_title(), "accepted");
        t.titles.window_title = "x\u{200b}\u{202e}\x07y".into();
        t.titles.icon_title = "i\u{200b}\u{202e}\x07j".into();
        t.process_batch(b"\x1b[20t");
        assert_eq!(t.output_buffer, "\x1b]Li\u{fffd}\u{fffd}j\x1b\\".as_bytes());
        assert_eq!(t.osc_reply_terminator, b"\x07");
        t.output_buffer.clear();
        t.process_batch(b"\x1b[21t");
        assert_eq!(t.output_buffer, "\x1b]lx\u{fffd}\u{fffd}y\x1b\\".as_bytes());
        assert_eq!(t.osc_reply_terminator, b"\x07");
        assert_eq!(t.titles.window_title, "x\u{200b}\u{202e}\x07y");
        assert_eq!(t.titles.icon_title, "i\u{200b}\u{202e}\x07j");
    }

    #[test]
    fn osc_icon_and_window_titles_are_tracked_separately() {
        let mut terminal = TerminalState::new(80, 24);

        terminal.process_input(b"\x1b]1;icon\x1b\\\x1b]2;window\x1b\\");
        terminal.process_input(b"\x1b[20t\x1b[21t");

        assert_eq!(
            String::from_utf8(terminal.get_output()).unwrap(),
            "\x1b]Licon\x1b\\\x1b]lwindow\x1b\\"
        );
    }

    #[test]
    fn osc7_reports_the_childs_cwd_through_the_terminal_state() {
        let mut terminal = TerminalState::new(80, 24);
        assert_eq!(terminal.current_working_dir(), None);

        terminal.process_input(b"\x1b]7;file://localhost/home/user/My%20Files\x1b\\");
        assert_eq!(terminal.current_working_dir(), Some("/home/user/My Files"));

        // An empty host is the shape `vte.sh` emits most often.
        terminal.process_input(b"\x1b]7;file:///tmp\x1b\\");
        assert_eq!(terminal.current_working_dir(), Some("/tmp"));

        // A bare absolute path is accepted too; some shells emit only that.
        terminal.process_input(b"\x1b]7;/srv\x1b\\");
        assert_eq!(terminal.current_working_dir(), Some("/srv"));

        // The retained cwd is bounded. It is cloned into every command zone
        // with no `cwd` of its own, written into the session snapshot and
        // inherited by every split, so an unbounded one is paid for over and
        // over; and a path past Linux's own 4 KiB pathname limit cannot name a
        // real directory anyway. An oversized report leaves the last accepted
        // directory alone rather than blanking it.
        let overlong = format!("/{}", "d".repeat(super::MAX_OSC7_CWD_BYTES));
        terminal.process_input(format!("\x1b]7;{overlong}\x1b\\").as_bytes());
        assert_eq!(terminal.current_working_dir(), Some("/srv"));
        // Percent-encoding does not buy extra room either: the cap is on the
        // decoded path.
        let encoded = "%64".repeat(super::MAX_OSC7_CWD_BYTES);
        terminal.process_input(format!("\x1b]7;file:///{encoded}\x1b\\").as_bytes());
        assert_eq!(terminal.current_working_dir(), Some("/srv"));

        // Exactly at the ceiling is still a directory.
        let at_cap = format!("/{}", "d".repeat(super::MAX_OSC7_CWD_BYTES - 1));
        terminal.process_input(format!("\x1b]7;{at_cap}\x1b\\").as_bytes());
        assert_eq!(terminal.current_working_dir(), Some(at_cap.as_str()));

        terminal.process_input("\x1b]7;/tmp/\u{202e}hidden\x1b\\".as_bytes());
        assert_eq!(terminal.current_working_dir(), Some(at_cap.as_str()));
        terminal.process_input("\x1b]7;/tmp/\u{200b}zwsp\x1b\\".as_bytes());
        assert_eq!(terminal.current_working_dir(), Some(at_cap.as_str()));
        terminal.process_input("\x1b]7;/tmp/\nhidden\x1b\\".as_bytes());
        assert_eq!(terminal.current_working_dir(), Some(at_cap.as_str()));
    }

    /// The reason OSC 7 could not be added without the host check: this value
    /// drives the file-tree sidebar and the cwd a split or a restored session
    /// inherits, so a shell on the far side of ssh must not be able to steer it.
    #[test]
    fn osc7_from_a_remote_host_does_not_move_the_local_cwd() {
        let mut terminal = TerminalState::new(80, 24);
        terminal.process_input(b"\x1b]7;file:///home/user\x1b\\");

        terminal.process_input(b"\x1b]7;file://definitely-remote.invalid/etc\x1b\\");
        assert_eq!(
            terminal.current_working_dir(),
            Some("/home/user"),
            "a rejected payload must leave the last known local directory alone"
        );

        // Malformed payloads are rejected on the same terms.
        for payload in [
            "\x1b]7;\x1b\\",
            "\x1b]7;relative/path\x1b\\",
            "\x1b]7;file://localhost/%zz\x1b\\",
            "\x1b]7;file://localhost/tmp/%00etc\x1b\\",
        ] {
            terminal.process_input(payload.as_bytes());
            assert_eq!(
                terminal.current_working_dir(),
                Some("/home/user"),
                "payload {payload:?} must be rejected"
            );
        }
    }

    #[test]
    fn osc_titles_are_bounded_and_safe_for_app_chrome() {
        let mut terminal = TerminalState::new(80, 24);
        terminal.process_input(b"\x1b]2;kept\x1b\\");
        let hostile = format!(
            "\x1b]2;safe\n\u{202e}{}tail\x1b\\",
            "x".repeat(MAX_TERMINAL_TITLE_CHARS + 64)
        );

        terminal.process_input(hostile.as_bytes());
        assert_eq!(terminal.titles.window_title, "kept");

        let oversized = format!(
            "\x1b]2;safe{}tail\x1b\\",
            "x".repeat(MAX_TERMINAL_TITLE_CHARS + 64)
        );
        terminal.process_input(oversized.as_bytes());
        assert_eq!(
            terminal.titles.window_title.chars().count(),
            MAX_TERMINAL_TITLE_CHARS
        );
        assert!(terminal.titles.window_title.starts_with("safe"));
        assert!(!terminal.titles.window_title.contains('\n'));
        assert!(!terminal.titles.window_title.ends_with("tail"));
        terminal.process_input("\x1b]2;ok\u{200b}title\x1b\\".as_bytes());
        assert!(!terminal.titles.window_title.contains('\u{200b}'));
        assert!(!terminal.titles.window_title.contains('\u{fffd}'));
        assert!(terminal.titles.window_title.starts_with("safe"));
    }

    #[test]
    fn xtwinops_save_and_restore_titles() {
        let mut terminal = TerminalState::new(80, 24);

        terminal.process_input(b"\x1b]0;base\x1b\\");
        terminal.process_input(b"\x1b[22;0t");
        terminal.process_input(b"\x1b]1;temp-icon\x1b\\\x1b]2;temp-window\x1b\\");
        terminal.process_input(b"\x1b[23;0t\x1b[20t\x1b[21t");

        assert_eq!(
            String::from_utf8(terminal.get_output()).unwrap(),
            "\x1b]Lbase\x1b\\\x1b]lbase\x1b\\"
        );
    }

    #[test]
    fn double_click_selects_full_url() {
        let mut terminal = TerminalState::new(64, 2);

        terminal.process_input(b"see https://example.com/path?a=1&b=2 now");
        terminal.select_word_at(0, 12);

        assert_eq!(
            terminal.copy_selection().as_deref(),
            Some("https://example.com/path?a=1&b=2")
        );
    }

    #[test]
    fn double_click_selects_file_path_with_line_number() {
        let mut terminal = TerminalState::new(64, 2);

        terminal.process_input(b"open src/main.rs:1480 please");
        terminal.select_word_at(0, 8);

        assert_eq!(
            terminal.copy_selection().as_deref(),
            Some("src/main.rs:1480")
        );
    }

    #[test]
    fn double_click_excludes_wrapping_punctuation() {
        let mut terminal = TerminalState::new(64, 2);

        terminal.process_input(b"(https://example.com/path), next");
        terminal.select_word_at(0, 10);

        assert_eq!(
            terminal.copy_selection().as_deref(),
            Some("https://example.com/path")
        );
    }

    #[test]
    fn double_click_drag_keeps_word_boundaries() {
        let mut terminal = TerminalState::new(64, 2);

        terminal.process_input(b"Cargo.lock  Cargo.toml  src  target");
        terminal.select_word_at(0, 4);
        terminal.extend_word_selection_to(0, 18);

        assert_eq!(
            terminal.copy_selection().as_deref(),
            Some("Cargo.lock  Cargo.toml")
        );
    }

    #[test]
    fn triple_click_drag_on_same_row_keeps_full_line() {
        let mut terminal = TerminalState::new(64, 2);

        terminal.process_input(b"Cargo.lock  Cargo.toml  src  target");
        terminal.start_selection((0, 0));
        terminal.update_selection((0, 63));
        terminal.extend_line_selection_to(0);

        assert_eq!(terminal.row_selection_cols(0), Some((0, 63)));
        assert_eq!(
            terminal.copy_selection().as_deref().map(str::trim_end),
            Some("Cargo.lock  Cargo.toml  src  target")
        );
    }

    #[test]
    fn bracketed_paste_mode_is_tracked() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b[?2004h");
        assert!(terminal.is_bracketed_paste_enabled());

        terminal.process_input(b"\x1b[?2004l");
        assert!(!terminal.is_bracketed_paste_enabled());
    }

    #[test]
    fn kitty_keyboard_flags_can_be_set_queried_and_popped() {
        // Inline agent TUIs (codex, kimi, claude, opencode on crossterm/ratatui)
        // push Kitty progressive-enhancement flags so Shift+Enter inserts a
        // newline instead of submitting. frost must honour disambiguate and
        // answer the query with the flags actually in effect.
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b[=1u");
        assert_eq!(terminal.keyboard_enhancement_flags(), 1);

        terminal.process_input(b"\x1b[?u");
        assert_eq!(
            String::from_utf8(terminal.get_output()).unwrap(),
            "\x1b[?1u"
        );

        terminal.process_input(b"\x1b[>5u");
        assert_eq!(terminal.keyboard_enhancement_flags(), 5);

        terminal.process_input(b"\x1b[<u");
        assert_eq!(terminal.keyboard_enhancement_flags(), 1);
    }

    #[test]
    fn xtmodkeys_and_xtfmtkeys_state_is_tracked() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b[>4;2m\x1b[>4;1f");

        assert_eq!(terminal.xterm_modify_other_keys(), 2);
        assert_eq!(terminal.xterm_format_other_keys(), 1);
    }

    #[test]
    fn protocol_state_preserves_frost_screen_swaps_and_reset_rules() {
        let mut terminal = TerminalState::new(8, 2);
        terminal.process_input(b"\x1b[>4;2m\x1b[>4;1f\x1b[=17u\x1b[>32768u\x1b[?1002;1006h");
        terminal.process_input(b"\x1b[?1049h\x1b[?u");
        assert_eq!(terminal.get_output(), b"\x1b[?0u");

        terminal.process_input(
            b"\x1b[=8u\x1b[>16384u\x1b[?12;1007;1034;1036h\x1b[4h\x1b[?6h\x1b[!p\x1b[?u\x1b[4$p\x1b[?6$p",
        );
        assert_eq!(terminal.get_output(), b"\x1b[?16384u\x1b[4;2$y\x1b[?6;2$y");
        for unsupported in [12, 1034, 1036] {
            assert!(!terminal.vt.protocol.modes().contains(&unsupported));
        }
        assert!(
            !terminal.is_alternate_scroll(),
            "DECSTR restores explicit1007 default-off"
        );
        assert_eq!(terminal.get_mouse_report(0, 0, 0).unwrap(), b"\x1b[<0;1;1M");

        terminal.process_input(b"\x1b[?1049l\x1b[?u\x1b[<0u\x1b[?u\x1b[?1049h\x1b[?u");
        assert_eq!(terminal.get_output(), b"\x1b[?32768u\x1b[?17u\x1b[?16384u");

        terminal.process_input(b"\x1bc\x1b[?u\x1b[?1049h\x1b[?u\x1b[<u\x1b[?u");
        assert_eq!(terminal.get_output(), b"\x1b[?0u\x1b[?0u\x1b[?0u");
        assert!(!terminal.is_mouse_enabled());
        assert_eq!(terminal.xterm_modify_other_keys(), 2);
        assert_eq!(terminal.xterm_format_other_keys(), 1);
    }

    #[test]
    fn mixed_dec_modes_commit_in_wire_order_before_queries() {
        // Frost reports physical CPR under DECOM. The 2;4 margins now span 1049 switches.
        for (modes, expected) in [
            (
                "6;1049",
                &b"\x1b[?6;1$y\x1b[?1049;1$y\x1b[2;1R\x1b[?6;1$y\x1b[?1049;2$y\x1b[2;1R"[..],
            ),
            (
                "1049;6",
                &b"\x1b[?6;1$y\x1b[?1049;1$y\x1b[2;1R\x1b[?6;2$y\x1b[?1049;2$y\x1b[4;5R"[..],
            ),
        ] {
            let input = format!(
                "\x1b[2;4r\x1b[4;5H\x1b[?{modes}h\x1b[?6;1049$p\x1b[6n\x1b[?1049l\x1b[?6;1049$p\x1b[6n"
            );
            for split in 0..=input.len() {
                let mut terminal = TerminalState::new(12, 5);
                terminal.process_input(&input.as_bytes()[..split]);
                terminal.process_input(&input.as_bytes()[split..]);
                assert_eq!(
                    terminal.get_output(),
                    expected,
                    "modes={modes}, split={split}"
                );
            }
        }
    }

    #[test]
    fn report_all_keys_follows_the_kitty_flag_not_theme_notifications() {
        let mut terminal = TerminalState::new(8, 2);

        // Mode 2031 is the in-band theme-change notification, not a keyboard
        // mode: it is tracked, but the keyboard stays in its legacy encoding.
        terminal.process_input(b"\x1b[?2031h");
        assert!(terminal.vt.protocol.modes().contains(&2031));
        assert!(!terminal.is_report_all_keys_enabled());

        terminal.process_input(b"\x1b[?2031l");
        assert!(!terminal.is_report_all_keys_enabled());

        terminal.process_input(b"\x1b[>8u");
        assert!(terminal.is_report_all_keys_enabled());

        terminal.process_input(b"\x1b[<u");
        assert!(!terminal.is_report_all_keys_enabled());
    }

    #[test]
    fn osc_5522_read_request_is_queued() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b]5522;type=read;Lg==\x1b\\");

        let requests = terminal.take_clipboard_read_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].kind, ClipboardReadKind::MimeList);
    }

    #[test]
    fn osc_5522_read_requests_are_bounded_per_ui_batch() {
        let mut terminal = TerminalState::new(8, 2);
        let request = b"\x1b]5522;type=read;Lg==\x1b\\";

        for _ in 0..64 {
            terminal.process_input(request);
        }

        assert_eq!(terminal.take_clipboard_read_requests().len(), 8);
    }

    #[test]
    fn osc_5522_read_rejects_spoofed_or_non_ascii_mime() {
        use base64::Engine as _;
        let mut terminal = TerminalState::new(8, 2);
        let encode = |text: &str| base64::engine::general_purpose::STANDARD.encode(text);

        terminal.process_input(
            format!(
                "\x1b]5522;type=read:mime={}\x1b\\",
                encode("text/plain\u{202e}")
            )
            .as_bytes(),
        );
        assert!(terminal.take_clipboard_read_requests().is_empty());

        terminal.process_input(
            format!("\x1b]5522;type=read:mime={}\x1b\\", encode("text/plain")).as_bytes(),
        );
        let requests = terminal.take_clipboard_read_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].kind,
            ClipboardReadKind::MimeData("text/plain".to_string())
        );
    }

    #[test]
    fn osc_4_palette_set_query_and_reset() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b]4;1;#112233;2;rgb:4455/6677/8899\x1b\\");
        assert_eq!(terminal.colors.dynamic_palette[1], Some((0x11, 0x22, 0x33)));
        assert_eq!(terminal.colors.dynamic_palette[2], Some((0x44, 0x66, 0x88)));

        terminal.process_input(b"\x1b]4;1;?;2;?\x1b\\");
        assert_eq!(
            String::from_utf8(terminal.get_output()).unwrap(),
            "\x1b]4;1;rgb:1111/2222/3333\x1b\\\x1b]4;2;rgb:4444/6666/8888\x1b\\"
        );

        terminal.process_input(b"\x1b]104;1\x1b\\");
        assert_eq!(terminal.colors.dynamic_palette[1], None);
        assert_eq!(terminal.colors.dynamic_palette[2], Some((0x44, 0x66, 0x88)));

        terminal.process_input(b"\x1b]104\x1b\\");
        assert_eq!(terminal.colors.dynamic_palette[2], None);
    }

    #[test]
    fn osc_110_111_112_reset_dynamic_colors() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b]10;#112233\x1b\\\x1b]11;#445566\x1b\\\x1b]12;#778899\x1b\\");
        assert_eq!(terminal.colors.dynamic_fg, Some((0x11, 0x22, 0x33)));
        assert_eq!(terminal.colors.dynamic_bg, Some((0x44, 0x55, 0x66)));
        assert_eq!(
            terminal.colors.dynamic_cursor_color,
            Some((0x77, 0x88, 0x99))
        );

        terminal.process_input(b"\x1b]110\x1b\\\x1b]111\x1b\\\x1b]112\x1b\\");
        assert_eq!(terminal.colors.dynamic_fg, None);
        assert_eq!(terminal.colors.dynamic_bg, None);
        assert_eq!(terminal.colors.dynamic_cursor_color, None);
    }

    #[test]
    fn decrqm_reports_5522_support() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b[?5522$p");

        assert_eq!(
            String::from_utf8(terminal.get_output()).unwrap(),
            "\x1b[?5522;2$y"
        );
    }

    #[test]
    fn decrqm_reports_common_vte_private_modes() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b[?1;6;7;25;47;66;1004;1006;1047;1048;1049;2004;2026;2031$p");
        assert_eq!(
            String::from_utf8(terminal.get_output()).unwrap(),
            "\x1b[?1;2$y\x1b[?6;2$y\x1b[?7;1$y\x1b[?25;1$y\x1b[?47;2$y\x1b[?66;2$y\x1b[?1004;2$y\x1b[?1006;2$y\x1b[?1047;2$y\x1b[?1048;2$y\x1b[?1049;2$y\x1b[?2004;2$y\x1b[?2026;2$y\x1b[?2031;2$y"
        );

        terminal.process_input(
            b"\x1b[?1h\x1b[?6h\x1b=\x1b[?1004h\x1b[?1006h\x1b[?1048h\x1b[?2004h\x1b[?2031h",
        );
        terminal.process_input(b"\x1b[?1;6;66;1004;1006;1048;2004;2031$p");
        assert_eq!(
            String::from_utf8(terminal.get_output()).unwrap(),
            "\x1b[?1;1$y\x1b[?6;1$y\x1b[?66;1$y\x1b[?1004;1$y\x1b[?1006;1$y\x1b[?1048;1$y\x1b[?2004;1$y\x1b[?2031;1$y"
        );
    }

    #[test]
    fn deckpam_and_deckpnm_toggle_application_keypad() {
        let mut terminal = TerminalState::new(8, 2);

        terminal.process_input(b"\x1b=");
        assert!(terminal.is_application_keypad());

        terminal.process_input(b"\x1b>");
        assert!(!terminal.is_application_keypad());
    }

    #[test]
    fn scrollback_viewport_pinned_when_new_output_arrives() {
        // Reading history while output streams in should not slide the viewport
        // toward the bottom: scroll_offset must compensate when push_scrollback
        // grows the deque.
        let mut terminal = TerminalState::new(2, 2);
        // Push three lines into scrollback.
        terminal.vt.screen.grid.get_mut(0, 0).character = 'A';
        terminal.vt.screen.grid.get_mut(1, 0).character = 'B';
        terminal.vt.screen.cursor_row = 1;
        terminal.process_input(b"\n");
        terminal.vt.screen.grid.get_mut(1, 0).character = 'C';
        terminal.process_input(b"\n");
        terminal.vt.screen.grid.get_mut(1, 0).character = 'D';
        terminal.process_input(b"\n");

        // Scroll up to view 'A','B'.
        terminal.set_scroll_offset(3);
        let before = terminal.get_visible_cells();
        let top_before = before[0][0].character;
        assert_eq!(top_before, 'A');

        // New line arrives — viewport must still show the same top row.
        terminal.vt.screen.grid.get_mut(1, 0).character = 'E';
        terminal.process_input(b"\n");
        let after = terminal.get_visible_cells();
        assert_eq!(after[0][0].character, 'A');
    }

    #[test]
    fn ind_preserves_column_and_scrolls_like_vte() {
        let mut terminal = TerminalState::new(4, 2);
        terminal.vt.screen.grid.get_mut(0, 0).character = 'A';
        terminal.vt.screen.grid.get_mut(1, 0).character = 'B';
        terminal.vt.screen.cursor_row = 1;
        terminal.vt.screen.cursor_col = 2;

        terminal.process_input(b"\x1bD");

        assert_eq!(terminal.vt.screen.cursor_row, 1);
        assert_eq!(terminal.vt.screen.cursor_col, 2);
        assert_eq!(terminal.scrollback.len(), 1);
        assert_eq!(terminal.scrollback[0].decompress()[0].character, 'A');
        assert_eq!(terminal.vt.screen.grid[0][0].character, 'B');
    }

    #[test]
    fn ri_scrolls_region_down_at_top_margin() {
        let mut terminal = TerminalState::new(4, 4);
        terminal.process_input(b"\x1b[2;3r");
        terminal.vt.screen.grid.get_mut(1, 0).character = 'B';
        terminal.vt.screen.grid.get_mut(2, 0).character = 'C';
        terminal.vt.screen.cursor_row = 1;
        terminal.vt.screen.cursor_col = 2;

        terminal.process_input(b"\x1bM");

        assert_eq!(terminal.vt.screen.cursor_row, 1);
        assert_eq!(terminal.vt.screen.cursor_col, 2);
        assert_eq!(terminal.vt.screen.grid[1][0].character, ' ');
        assert_eq!(terminal.vt.screen.grid[2][0].character, 'B');
        assert_eq!(terminal.vt.screen.grid[3][0].character, ' ');
    }

    #[test]
    fn alt_buffer_switch_clears_selection_and_keeps_global_margins() {
        let mut terminal = TerminalState::new(4, 4);
        // Set a partial scroll region and a selection on the main buffer.
        terminal.process_input(b"\x1b[2;3r");
        assert_eq!(terminal.vt.screen.scroll_region_top, 1);
        assert_eq!(terminal.vt.screen.scroll_region_bottom, 2);
        terminal.start_selection((0, 0));
        terminal.update_selection((1, 1));
        assert!(terminal.selection.is_some());

        // Enter alt buffer.
        terminal.process_input(b"\x1b[?1049h");

        assert!(terminal.is_alt_buffer_active());
        assert!(
            terminal.selection.is_none(),
            "selection must clear on alt switch"
        );
        assert_eq!(terminal.vt.screen.scroll_region_top, 1);
        assert_eq!(terminal.vt.screen.scroll_region_bottom, 2);

        // Restore some region & selection in alt buffer, then leave.
        terminal.process_input(b"\x1b[1;2r");
        terminal.start_selection((0, 0));
        terminal.update_selection((1, 1));
        terminal.process_input(b"\x1b[?1049l");

        assert!(!terminal.is_alt_buffer_active());
        assert!(
            terminal.selection.is_none(),
            "selection must clear on alt restore"
        );
        assert_eq!(terminal.vt.screen.scroll_region_top, 0);
        assert_eq!(terminal.vt.screen.scroll_region_bottom, 1);
    }

    #[test]
    fn structural_blank_lines_honor_background_color_erase() {
        let expected = Color::Rgb(40, 44, 52);

        let mut scrolled_up = TerminalState::new(4, 3);
        scrolled_up.process_input(b"\x1b[48;2;40;44;52m\x1b[3;1H\n");
        assert!(scrolled_up.vt.screen.grid[2]
            .iter()
            .all(|cell| cell.background == expected));

        let mut scrolled_down = TerminalState::new(4, 3);
        scrolled_down.process_input(b"\x1b[48;2;40;44;52m\x1b[1;1H\x1bM");
        assert!(scrolled_down.vt.screen.grid[0]
            .iter()
            .all(|cell| cell.background == expected));

        let mut inserted = TerminalState::new(4, 3);
        inserted.process_input(b"\x1b[48;2;40;44;52m\x1b[2;1H\x1b[L");
        assert!(inserted.vt.screen.grid[1]
            .iter()
            .all(|cell| cell.background == expected));

        let mut deleted = TerminalState::new(4, 3);
        deleted.process_input(b"\x1b[48;2;40;44;52m\x1b[2;1H\x1b[M");
        assert!(deleted.vt.screen.grid[2]
            .iter()
            .all(|cell| cell.background == expected));
    }

    #[test]
    fn resizing_hidden_primary_screen_does_not_inherit_alt_background() {
        let mut terminal = TerminalState::new(4, 2);
        terminal.process_input(b"main");

        terminal.process_input(b"\x1b[?1049h");
        terminal.process_input(b"\x1b[44m");
        assert_eq!(terminal.vt.screen.current_bg, Color::Blue);

        terminal.on_resize(6, 2);
        terminal.process_input(b"\x1b[?1049l");

        assert_eq!(terminal.vt.screen.current_bg, Color::Default);
        assert_eq!(terminal.global_bg, Color::Default);
        assert_eq!(terminal.vt.screen.grid[0][4].background, Color::Default);
        assert_eq!(terminal.vt.screen.grid[0][5].background, Color::Default);
        assert_eq!(terminal.vt.screen.grid[1][0].background, Color::Default);
    }

    #[test]
    fn alt_buffer_restores_primary_cursor_shape_and_dynamic_colors() {
        let mut terminal = TerminalState::new(8, 2);
        terminal.process_input(b"\x1b]10;#112233\x1b\\\x1b]11;#445566\x1b\\\x1b]12;#778899\x1b\\");
        terminal.process_input(b"\x1b[3 q");
        terminal.process_input(b"\x1b]4;1;#abcdef\x1b\\");

        terminal.process_input(b"\x1b[?1049h");
        terminal.process_input(b"\x1b]10;#010203\x1b\\\x1b]11;#040506\x1b\\\x1b]12;#070809\x1b\\");
        terminal.process_input(b"\x1b[5 q");
        terminal.process_input(b"\x1b]4;1;#102030\x1b\\");
        terminal.process_input(b"\x1b[?1049l");

        assert_eq!(terminal.vt.screen.cursor_shape, CursorShape::Underline);
        assert_eq!(terminal.colors.dynamic_fg, Some((0x11, 0x22, 0x33)));
        assert_eq!(terminal.colors.dynamic_bg, Some((0x44, 0x55, 0x66)));
        assert_eq!(
            terminal.colors.dynamic_cursor_color,
            Some((0x77, 0x88, 0x99))
        );
        assert_eq!(terminal.colors.dynamic_palette[1], Some((0xab, 0xcd, 0xef)));
    }

    #[test]
    fn erase_display_archives_visible_primary_screen_into_scrollback() {
        let mut terminal = TerminalState::new(8, 3);
        terminal.process_input(b"one\r\ntwo\r\nthree");

        terminal.process_input(b"\x1b[2J");

        assert_eq!(terminal.scrollback.len(), 3);
        assert_eq!(terminal.scrollback[0].decompress()[0].character, 'o');
        assert_eq!(terminal.scrollback[1].decompress()[0].character, 't');
        assert_eq!(terminal.scrollback[2].decompress()[0].character, 't');
        assert!(terminal
            .vt
            .screen
            .grid
            .iter()
            .flatten()
            .all(|cell| cell.character == ' '));
    }

    #[test]
    fn erase_scrollback_rebases_live_and_completed_block_rows() {
        let mut terminal = TerminalState::new(20, 4);
        emit_zone(&mut terminal, 0);
        emit_zone(&mut terminal, 1);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07draft");
        let old_scrollback = terminal.scrollback_len();
        let old_prompt = terminal.live_prompt_row().expect("live prompt");
        let old_zone_rows: Vec<usize> = terminal
            .command_zones
            .iter()
            .map(|zone| zone.prompt_start)
            .collect();
        assert!(old_scrollback > 0);

        terminal.process_input(b"\x1b[3J");

        assert_eq!(terminal.scrollback_len(), 0);
        assert_eq!(
            terminal.live_prompt_row(),
            Some(old_prompt.saturating_sub(old_scrollback))
        );
        for (zone, old_row) in terminal.command_zones.iter().zip(old_zone_rows) {
            if old_row < old_scrollback {
                assert!(zone.rows_evicted);
                assert_eq!(zone.output_start, None);
            } else {
                assert!(!zone.rows_evicted);
                assert_eq!(zone.prompt_start, old_row - old_scrollback);
            }
        }
    }

    #[test]
    fn entering_alt_buffer_does_not_archive_primary_screen() {
        let mut terminal = TerminalState::new(4, 3);
        terminal.process_input(b"main");

        terminal.process_input(b"\x1b[?1049h");

        assert!(terminal.scrollback.is_empty());
        assert!(terminal.is_alt_buffer_active());
    }

    #[test]
    fn alternate_modes_follow_xterm_cursor_slots_and_restore_primary_row_identity() {
        // CPR checkpoints captured from a 12x6 xterm. DECSET 1049 saves in
        // the current screen's DECSC slot, including on repeated entry.
        for (mode, after_exit, after_decrc) in [
            (47, (4, 6), (2, 5)),
            (1047, (4, 6), (2, 5)),
            (1049, (3, 12), (3, 12)),
        ] {
            let mut terminal = TerminalState::new(12, 6);
            let check = |terminal: &mut TerminalState, (row, col)| {
                terminal.process_input(b"\x1b[6n");
                assert_eq!(
                    terminal.get_output(),
                    format!("\x1b[{row};{col}R").as_bytes()
                );
            };
            terminal.process_input(b"\x1b[2;5H\x1b7\x1b[31;44m\x1b[3;12HX");
            let primary_id = terminal
                .vt
                .screen
                .grid
                .raw_row_id(2)
                .expect("tracked primary row");
            terminal.process_input(format!("\x1b[?{mode}h").as_bytes());
            assert_ne!(terminal.vt.screen.grid.raw_row_id(2), Some(primary_id));
            check(&mut terminal, (3, 12));
            terminal.process_input(b"\x1b[33;42m\x1b[4;6H\x1b[?1049h\x1b[?7l");
            check(&mut terminal, (4, 6));
            terminal.process_input(format!("\x1b[?{mode}l").as_bytes());
            assert_eq!(terminal.vt.screen.grid.raw_row_id(2), Some(primary_id));
            check(&mut terminal, after_exit);
            terminal.process_input(b"\x1b8");
            check(&mut terminal, after_decrc);
        }
    }

    #[test]
    fn printable_at_last_column_defers_autowrap_until_next_printable() {
        let mut terminal = TerminalState::new(4, 3);

        terminal.process_input(b"abcd");

        assert_eq!(terminal.vt.screen.cursor_row, 0);
        assert_eq!(terminal.vt.screen.cursor_col, 3);
        assert!(terminal.vt.screen.pending_wrap);
        assert!(terminal.scrollback.is_empty());

        terminal.process_input(b"X");

        assert_eq!(terminal.vt.screen.cursor_row, 1);
        assert_eq!(terminal.vt.screen.cursor_col, 1);
        assert_eq!(terminal.vt.screen.grid[1][0].character, 'X');
        assert!(terminal.vt.screen.grid.row_wrapped[0]);
    }

    #[test]
    fn autowrap_disabled_overwrites_last_column() {
        let mut terminal = TerminalState::new(3, 3);

        terminal.process_input(b"\x1b[?7l");
        terminal.process_input(b"abcd");

        assert_eq!(terminal.vt.screen.cursor_row, 0);
        assert_eq!(terminal.vt.screen.cursor_col, 2);
        assert!(!terminal.vt.screen.pending_wrap);
        assert_eq!(terminal.vt.screen.grid[0][0].character, 'a');
        assert_eq!(terminal.vt.screen.grid[0][1].character, 'b');
        assert_eq!(terminal.vt.screen.grid[0][2].character, 'd');
    }

    #[test]
    fn decrc_restores_pending_wrap_state() {
        let mut terminal = TerminalState::new(6, 3);

        terminal.process_input(b"P>");
        terminal.process_input(b"\x1b7");
        assert!(!terminal.vt.screen.pending_wrap);

        terminal.process_input(b"\x1b[6GR");
        assert_eq!(terminal.vt.screen.cursor_col, 5);
        assert!(terminal.vt.screen.pending_wrap);

        terminal.process_input(b"\x1b8");
        assert_eq!(terminal.vt.screen.cursor_row, 0);
        assert_eq!(terminal.vt.screen.cursor_col, 2);
        assert!(!terminal.vt.screen.pending_wrap);

        terminal.process_input(b"x");
        assert_eq!(terminal.vt.screen.cursor_row, 0);
        assert_eq!(terminal.vt.screen.cursor_col, 3);
        assert_eq!(terminal.vt.screen.grid[0][2].character, 'x');
    }

    #[test]
    fn disable_alt_screen_ignores_alt_buffer_switch_sequences() {
        let mut terminal = TerminalState::new(4, 3);
        terminal.set_disable_alt_screen(true);
        terminal.process_input(b"main");

        terminal.process_input(b"\x1b[?1049h");
        terminal.process_input(b"\x1b[2;2HXY");
        terminal.process_input(b"\x1b[?1049l");

        assert!(!terminal.is_alt_buffer_active());
        assert_eq!(terminal.vt.screen.grid[0][0].character, 'm');
        assert_eq!(terminal.vt.screen.grid[1][1].character, 'X');
        assert_eq!(terminal.vt.screen.grid[1][2].character, 'Y');
    }

    #[test]
    fn enabling_disable_alt_screen_restores_an_active_primary_buffer() {
        let mut terminal = TerminalState::new(6, 3);
        terminal.process_input(b"main");
        terminal.process_input(b"\x1b[?1049h");
        assert!(terminal.is_alt_buffer_active());

        terminal.set_disable_alt_screen(true);

        assert!(!terminal.is_alt_buffer_active());
        assert_eq!(terminal.vt.screen.grid[0][0].character, 'm');
        terminal.process_input(b"\x1b[?1049h");
        assert!(!terminal.is_alt_buffer_active());
    }

    #[test]
    fn shared_mouse_encoding_follows_fragmented_host_mode_changes() {
        let stream = b"\x1b[?1002h\x1b[?1005h\x1b[?1015h\x1b[?1006h";
        for split in 0..=stream.len() {
            let mut terminal = TerminalState::new(20, 5);
            terminal.process_input(&stream[..split]);
            terminal.process_input(&stream[split..]);
            assert_eq!(
                terminal.get_mouse_report(0, 299, 10).unwrap(),
                b"\x1b[<0;300;11M"
            );
            terminal.process_input(b"\x1b[?1006l");
            assert_eq!(
                terminal.get_mouse_release_report(2, 299, 10).unwrap(),
                b"\x1b[35;300;11M"
            );
            terminal.process_input(b"\x1b[?1015l");
            assert_eq!(
                terminal.get_mouse_report(0, 299, 10).unwrap(),
                b"\x1b[M \xc5\x8c+"
            );
            assert_eq!(
                terminal.get_mouse_report(96, 0, 0).unwrap(),
                b"\x1b[M\xc2\x80!!"
            );
            assert_eq!(
                terminal.get_mouse_report(255, 0, 0).unwrap(),
                b"\x1b[M\xc4\x9f!!"
            );
            terminal.process_input(b"\x1b[?1002l");
            assert!(terminal.get_mouse_report(0, 0, 0).is_none());
            terminal.process_input(b"\x1bc");
            assert!(terminal.get_mouse_release_report(0, 0, 0).is_none());
        }
    }

    #[test]
    fn shared_mouse_release_modifiers_follow_fragmented_host_modes() {
        let sequences: &[(&[u8], &[u8])] = &[
            (b"\x1b[?1002h", b"\x1b[M?!!"),
            (b"\x1b[?1005h", b"\x1b[M?!!"),
            (b"\x1b[?1015h", b"\x1b[63;1;1M"),
            (b"\x1b[?1006h", b"\x1b[<30;1;1m"),
            (b"\x1b[?1006l", b"\x1b[63;1;1M"),
            (b"\x1b[?1015l", b"\x1b[M?!!"),
            (b"\x1b[?1005l", b"\x1b[M?!!"),
        ];
        for split in 0..=8 {
            let mut terminal = TerminalState::new(20, 5);
            for &(sequence, expected) in sequences {
                let split = split.min(sequence.len());
                terminal.process_input(&sequence[..split]);
                terminal.process_input(&sequence[split..]);
                assert_eq!(
                    terminal.get_mouse_release_report(30, 0, 0).unwrap(),
                    expected
                );
            }
            for byte in b"\x1b[?1002l" {
                terminal.process_input(&[*byte]);
            }
            assert!(terminal.get_mouse_release_report(30, 0, 0).is_none());
            terminal.process_input(b"\x1bc");
            assert!(terminal.get_mouse_release_report(30, 0, 0).is_none());
        }
    }

    #[test]
    fn sgr_mouse_report_is_not_capped_at_255() {
        let mut terminal = TerminalState::new(400, 50);
        // Enable mouse tracking + SGR encoding.
        terminal.process_input(b"\x1b[?1000h\x1b[?1006h");

        let report = terminal.get_mouse_report(0, 299, 10).unwrap();
        // 1-indexed: column 300, row 11. Pre-fix this would have been 256.
        assert_eq!(report, b"\x1b[<0;300;11M");

        let release = terminal.get_mouse_release_report(0, 299, 10).unwrap();
        assert_eq!(release, b"\x1b[<0;300;11m");
    }

    #[test]
    fn x10_mouse_report_uses_raw_bytes() {
        let mut terminal = TerminalState::new(120, 50);
        terminal.process_input(b"\x1b[?1000h");

        let report = terminal.get_mouse_report(0, 100, 10).unwrap();
        assert_eq!(report, vec![0x1b, b'[', b'M', 32, 133, 43]);

        let release = terminal.get_mouse_release_report(0, 100, 10).unwrap();
        assert_eq!(release, vec![0x1b, b'[', b'M', 35, 133, 43]);
    }

    #[test]
    fn utf8_mouse_report_encodes_coordinates_as_utf8() {
        let mut terminal = TerminalState::new(400, 50);
        terminal.process_input(b"\x1b[?1000h\x1b[?1005h");

        let report = terminal.get_mouse_report(0, 299, 10).unwrap();
        assert_eq!(report, b"\x1b[M \xc5\x8c+");

        let release = terminal.get_mouse_release_report(0, 299, 10).unwrap();
        assert_eq!(release, b"\x1b[M#\xc5\x8c+");
    }

    #[test]
    fn urxvt_mouse_report_uses_decimal_csi_format() {
        let mut terminal = TerminalState::new(400, 50);
        terminal.process_input(b"\x1b[?1000h\x1b[?1015h");

        let report = terminal.get_mouse_report(0, 299, 10).unwrap();
        assert_eq!(report, b"\x1b[32;300;11M");

        let release = terminal.get_mouse_release_report(0, 299, 10).unwrap();
        assert_eq!(release, b"\x1b[35;300;11M");
    }

    /// Emit one complete OSC 133 command zone: prompt, command line, output.
    fn emit_zone(terminal: &mut TerminalState, index: usize) {
        terminal.process_input(b"\x1b]133;A\x07\x1b]133;B\x07");
        terminal.process_input(format!("$ cmd{index}\r\n").as_bytes());
        terminal.process_input(b"\x1b]133;C\x07");
        terminal.process_input(b"out\r\nout\r\nout\r\n");
        terminal.process_input(b"\x1b]133;D;0\x07");
    }

    /// Text content of one `search_lines` row, mirroring a raw cell scan.
    fn search_line_text(line: super::SearchLine<'_>) -> String {
        match line {
            super::SearchLine::Text(text) => text.to_string(),
            super::SearchLine::Cells(cells) => cells.iter().map(|cell| cell.character).collect(),
            super::SearchLine::Scrollback(line) => line
                .decompress()
                .iter()
                .map(|cell| cell.character)
                .collect(),
        }
    }

    /// Text content of an absolute buffer row (scrollback + live grid).
    fn buffer_row_text(terminal: &TerminalState, row: usize) -> String {
        terminal
            .search_lines()
            .nth(row)
            .map(search_line_text)
            .unwrap_or_default()
    }

    #[test]
    fn search_lines_borrows_plain_scrollback_and_decodes_wide_rows() {
        let mut terminal = TerminalState::new(32, 4);
        terminal.process_input(b"plain alpha row\r\n");
        terminal.process_input("wide 中x row\r\n".as_bytes());
        terminal.process_input(b"\x1b[31mstyled beta row\x1b[m\r\n");
        terminal.process_input(b"filler one\r\nfiller two\r\nfiller three\r\n");

        // The first three rows scrolled into history: plain text stays a
        // borrowed string while styled/wide rows keep encoded cell data.
        assert!(matches!(
            terminal.scrollback[0].content(),
            jterm_engine::ScrollbackContent::Plain(..)
        ));
        assert!(matches!(
            terminal.scrollback[1].content(),
            jterm_engine::ScrollbackContent::Encoded(_)
        ));
        assert!(matches!(
            terminal.scrollback[2].content(),
            jterm_engine::ScrollbackContent::Encoded(_)
        ));

        let mut cache = None;
        let (matches, _) = crate::search::SearchEngine::search_lines(
            terminal.search_lines(),
            "alpha",
            false,
            true,
            &mut cache,
        );
        assert_eq!(
            matches,
            vec![crate::search::SearchMatch {
                line: 0,
                col_start: 6,
                col_end: 11,
            }]
        );

        // Wide characters in encoded rows still span their continuation
        // cell when the rows around them are borrowed text.
        let (matches, _) = crate::search::SearchEngine::search_lines(
            terminal.search_lines(),
            "中x",
            false,
            true,
            &mut cache,
        );
        assert_eq!(
            matches,
            vec![crate::search::SearchMatch {
                line: 1,
                col_start: 5,
                col_end: 8,
            }]
        );
    }

    #[test]
    fn command_zones_shift_and_lose_rows_as_scrollback_trims() {
        // DELIBERATE v3 semantic change: v2 dropped a zone once its prompt
        // row was trimmed; with output snapshotted at `D` the entry now
        // outlives its rows as a rows-evicted zone (id, metadata, snapshot).
        const MAX: usize = 8;
        let mut terminal = TerminalState::new(20, 4);
        terminal.set_max_scrollback(MAX);

        emit_zone(&mut terminal, 0);
        emit_zone(&mut terminal, 1);
        assert_eq!(terminal.command_zones.len(), 2);
        let first = terminal.command_zones[0].prompt_start;
        assert!(buffer_row_text(&terminal, first).starts_with("$ cmd0"));

        // Fill to capacity, then trim exactly enough rows to push the first
        // zone's prompt off the top.
        let fills = (MAX - terminal.scrollback_len()) + first + 1;
        for _ in 0..fills {
            terminal.process_input(b"fill\r\n");
        }
        assert_eq!(terminal.command_zones.len(), 2);
        let evicted = &terminal.command_zones[0];
        assert!(evicted.rows_evicted);
        assert_eq!(evicted.output_start, None);
        assert_eq!(evicted.output_end, None);
        // …but its snapshot still answers the copy/Markdown paths.
        assert_eq!(
            terminal
                .zone_output_text(terminal.command_zones[0].id)
                .as_deref(),
            Some("out\nout\nout")
        );
        // The in-range zone still anchors the second command's prompt.
        let shifted = terminal.command_zones[1].prompt_start;
        assert!(!terminal.command_zones[1].rows_evicted);
        assert!(
            buffer_row_text(&terminal, shifted).starts_with("$ cmd1"),
            "zone anchors {:?}",
            buffer_row_text(&terminal, shifted)
        );
        // Evicted zones stop contributing rows to prompt navigation.
        assert_eq!(terminal.prompt_rows().count(), 1);

        // Trim past the second prompt as well: both entries survive, evicted.
        let fills = terminal.command_zones[1].prompt_start + 1;
        for _ in 0..fills {
            terminal.process_input(b"fill\r\n");
        }
        assert_eq!(terminal.command_zones.len(), 2);
        assert!(terminal.command_zones.iter().all(|zone| zone.rows_evicted));
        assert_eq!(terminal.prompt_rows().count(), 0);
    }

    #[test]
    fn zone_state_accessors_expose_the_live_block_boundary() {
        let mut terminal = TerminalState::new(40, 8);
        assert_eq!(terminal.running_zone_start(), None);
        assert_eq!(terminal.live_prompt_row(), None);

        terminal.process_input(b"\x1b]133;A\x07$ ");
        let prompt = terminal.live_prompt_row().expect("prompt started");
        terminal.process_input(b"\x1b]133;B\x07sleep 5\r\n");
        assert_eq!(terminal.live_prompt_row(), Some(prompt));
        assert_eq!(terminal.running_zone_start(), None);

        // `C` flips the block from "editing" to "running": the accent stripe
        // anchors at the same prompt row until `D` completes the zone.
        terminal.process_input(b"\x1b]133;C\x07");
        assert_eq!(terminal.live_prompt_row(), None);
        assert_eq!(terminal.running_zone_start(), Some(prompt));
        assert!(terminal.running_duration_ms().is_some());

        terminal.process_input(b"\x1b]133;D;0\x07");
        assert_eq!(terminal.running_zone_start(), None);
        assert_eq!(terminal.live_prompt_row(), None);
        assert_eq!(terminal.running_duration_ms(), None);
    }

    #[test]
    fn clear_completed_blocks_preserves_idle_prompt_and_monotonic_ids() {
        let mut terminal = TerminalState::new(40, 6);
        emit_zone(&mut terminal, 0);
        emit_zone(&mut terminal, 1);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07draft");
        let next_id = terminal.next_zone_id;
        let prompt_before = terminal.live_prompt_row().expect("live prompt");
        let scrollback_before = terminal.scrollback_len();
        assert_eq!(terminal.command_zones.len(), 2);
        assert!(terminal.captured_output_bytes > 0);

        assert_eq!(terminal.clear_completed_blocks(), 2);

        assert!(terminal.command_zones.is_empty());
        assert_eq!(terminal.captured_output_bytes, 0);
        assert_eq!(terminal.scroll_offset, 0);
        assert_eq!(terminal.next_zone_id, next_id);
        assert_eq!(
            terminal.live_prompt_row(),
            Some(prompt_before.saturating_sub(prompt_before.min(scrollback_before)))
        );
        let retained: String = terminal.search_lines().map(search_line_text).collect();
        assert!(
            retained.contains("$ draft"),
            "retained buffer: {retained:?}"
        );
        assert!(!retained.contains("cmd0"), "retained buffer: {retained:?}");
        assert!(!retained.contains("cmd1"), "retained buffer: {retained:?}");

        // The still-live editor completes normally, and a stale pre-clear id
        // cannot alias the newly created zone.
        terminal.process_input(b"\r\n\x1b]133;C\x07new output\r\n\x1b]133;D;0\x07");
        assert_eq!(terminal.command_zones.len(), 1);
        assert_eq!(terminal.command_zones[0].id, next_id);
        assert_eq!(terminal.command_zones[0].command.as_deref(), Some("draft"));
    }

    #[test]
    fn clear_completed_blocks_keeps_a_running_block_that_reached_scrollback() {
        let mut terminal = TerminalState::new(32, 4);
        emit_zone(&mut terminal, 0);
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07sleep 5\r\n\x1b]133;C\x07start\r\nline2\r\nline3\r\nline4\r\n",
        );
        let start_before = terminal.running_zone_start().expect("running block");
        assert!(start_before < terminal.scrollback_len());

        assert_eq!(terminal.clear_completed_blocks(), 1);

        assert!(terminal.is_command_running());
        assert_eq!(terminal.running_zone_start(), Some(0));
        let retained: String = terminal.search_lines().map(search_line_text).collect();
        assert!(
            retained.contains("sleep 5"),
            "retained buffer: {retained:?}"
        );
        assert!(retained.contains("line4"), "retained buffer: {retained:?}");
        assert!(!retained.contains("cmd0"), "retained buffer: {retained:?}");

        terminal.process_input(b"done\r\n\x1b]133;D;0\x07");
        assert_eq!(terminal.command_zones.len(), 1);
        assert_eq!(
            terminal.command_zones[0].command.as_deref(),
            Some("sleep 5")
        );
        assert_eq!(
            terminal
                .zone_output_text(terminal.command_zones[0].id)
                .as_deref(),
            Some("start\nline2\nline3\nline4\ndone")
        );
    }

    #[test]
    fn clear_completed_blocks_removes_finished_graphics_and_keeps_live_graphics() {
        let mut terminal = TerminalState::new(30, 8);
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07image old\r\n\x1b]133;C\x07\x1b_Gf=32,s=1,v=1,a=T,i=51;AQIDBA==\x1b\\\r\n\x1b]133;D;0\x07",
        );
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07image live\r\n\x1b]133;C\x07\x1b_Gf=32,s=1,v=1,a=T,i=52;BQYHCA==\x1b\\",
        );
        assert!(terminal.is_command_running());
        assert_eq!(terminal.kitty_graphics.get_placements().len(), 2);
        assert!(terminal.kitty_graphics.get_image(51).is_some());
        assert!(terminal.kitty_graphics.get_image(52).is_some());

        assert_eq!(terminal.clear_completed_blocks(), 1);

        let placements = terminal.kitty_graphics.get_placements();
        assert_eq!(placements.len(), 1);
        assert_eq!(placements[0].image_id, 52);
        assert!(terminal.kitty_graphics.get_image(51).is_none());
        assert!(terminal.kitty_graphics.get_image(52).is_some());
        assert_eq!(terminal.kitty_graphics.image_count(), 1);
        assert!(terminal.is_command_running());

        terminal.process_input(b"\r\n\x1b]133;D;0\x07");
        assert_eq!(
            terminal
                .command_zones
                .back()
                .and_then(|zone| zone.command.as_deref()),
            Some("image live")
        );
    }

    #[test]
    fn clear_completed_blocks_is_a_noop_without_finished_zones() {
        let mut terminal = TerminalState::new(20, 3);
        terminal.process_input(b"plain text");
        let before: String = terminal.search_lines().map(search_line_text).collect();

        assert_eq!(terminal.clear_completed_blocks(), 0);

        let after: String = terminal.search_lines().map(search_line_text).collect();
        assert_eq!(after, before);
    }

    #[test]
    fn process_history_budget_keeps_frost_undo_atomic_and_restores_without_a_second_charge() {
        use jterm_engine::retained_history::{HistoryBudget, RetainedHistory, RetainedRow};
        use std::sync::Arc;

        let seed = |terminal: &mut TerminalState| {
            emit_zone(terminal, 0);
            emit_zone(terminal, 1);
            terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07draft");
        };
        let mut calibration = TerminalState::new(40, 6);
        seed(&mut calibration);
        assert_eq!(calibration.clear_completed_blocks(), 2);
        let stash = calibration.cleared_blocks.as_ref().unwrap();
        let capacity = calibration.scrollback.retained_bytes()
            + stash.scrollback.retained_bytes()
            + stash.grid_rows.retained_bytes();
        assert!(stash.grid_rows.retained_bytes() > 0);

        let budget = Arc::new(HistoryBudget::new(capacity));
        let mut terminal = TerminalState::new(40, 6);
        terminal.scrollback = RetainedHistory::with_process_budget(capacity, Arc::clone(&budget));
        seed(&mut terminal);
        struct PeerCharge(usize);
        impl RetainedRow for PeerCharge {
            fn retained_bytes(&self) -> usize {
                self.0
            }
        }
        let mut peer = RetainedHistory::with_process_budget(capacity, Arc::clone(&budget));
        assert!(peer.push_back(PeerCharge(capacity - terminal.scrollback.retained_bytes())));
        let prior: String = terminal.search_lines().map(search_line_text).collect();
        assert_eq!(terminal.clear_completed_blocks(), 0);
        assert!(terminal.cleared_blocks.is_none());
        assert_eq!(terminal.command_zones.len(), 2);
        assert_eq!(
            terminal
                .search_lines()
                .map(search_line_text)
                .collect::<String>(),
            prior
        );

        drop(peer);
        assert_eq!(terminal.clear_completed_blocks(), 2);
        assert_eq!(budget.usage().retained_bytes, capacity);
        assert_eq!(terminal.undo_clear_completed_blocks(), 2);
        assert_eq!(budget.usage().retained_bytes, capacity);
        assert!(terminal
            .command_zones
            .iter()
            .all(|zone| terminal.finished_output_range(zone.id).is_some()));
        assert!(
            buffer_row_text(&terminal, terminal.live_prompt_row().unwrap()).contains("$ draft")
        );
    }

    #[test]
    fn undo_clear_completed_blocks_restores_zones_rows_and_live_prompt() {
        let mut terminal = TerminalState::new(40, 6);
        emit_zone(&mut terminal, 0);
        emit_zone(&mut terminal, 1);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07draft");
        let next_id = terminal.next_zone_id;
        let output_before: Vec<Option<String>> = terminal
            .command_zones
            .iter()
            .map(|zone| terminal.zone_output_text(zone.id))
            .collect();
        let captured_before = terminal.captured_output_bytes;
        assert!(captured_before > 0);
        assert!(terminal
            .command_zones
            .iter()
            .all(|zone| terminal.finished_output_range(zone.id).is_some()));

        assert_eq!(terminal.clear_completed_blocks(), 2);
        assert!(terminal.command_zones.is_empty());

        assert_eq!(terminal.undo_clear_completed_blocks(), 2);

        // Zones return with their ids, commands, outputs, and provenance.
        assert_eq!(terminal.command_zones.len(), 2);
        assert_eq!(terminal.captured_output_bytes, captured_before);
        for (index, zone) in terminal.command_zones.iter().enumerate() {
            assert_eq!(zone.id, index as u64);
            assert_eq!(
                zone.command.as_deref(),
                Some(format!("$ cmd{index}").as_str())
            );
            assert!(
                buffer_row_text(&terminal, zone.prompt_start).contains(&format!("cmd{index}")),
                "restored prompt row for cmd{index}"
            );
            assert_eq!(
                terminal.zone_output_text(zone.id),
                output_before[index],
                "restored output for cmd{index}"
            );
            assert!(
                terminal.finished_output_range(zone.id).is_some(),
                "restored output provenance for cmd{index}"
            );
        }
        // The live draft prompt still owns the bottom of the buffer, and the
        // stash was consumed on the way out.
        let prompt_row = terminal.live_prompt_row().expect("live prompt");
        assert!(buffer_row_text(&terminal, prompt_row).contains("$ draft"));
        assert_eq!(terminal.undo_clear_completed_blocks(), 0);

        // Completing the still-live editor appends after the restored zones
        // with the monotonic id a stale pre-clear id cannot alias.
        terminal.process_input(b"\r\n\x1b]133;C\x07new output\r\n\x1b]133;D;0\x07");
        assert_eq!(terminal.command_zones.len(), 3);
        let last = terminal.command_zones.back().expect("new zone");
        assert_eq!(last.id, next_id);
        assert_eq!(last.command.as_deref(), Some("draft"));
    }

    #[test]
    fn undo_clear_completed_blocks_restores_a_running_block_boundary_exactly() {
        let mut terminal = TerminalState::new(32, 4);
        emit_zone(&mut terminal, 0);
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07sleep 5\r\n\x1b]133;C\x07start\r\nline2\r\nline3\r\nline4\r\n",
        );
        let start_before = terminal.running_zone_start().expect("running block");
        // The live lifecycle reached scrollback, so no grid rows are blanked
        // and undo restores the exact pre-clear buffer.
        assert!(start_before < terminal.scrollback_len());
        let buffer_before: String = terminal.search_lines().map(search_line_text).collect();

        assert_eq!(terminal.clear_completed_blocks(), 1);
        assert_eq!(terminal.undo_clear_completed_blocks(), 1);

        assert_eq!(terminal.running_zone_start(), Some(start_before));
        let buffer_after: String = terminal.search_lines().map(search_line_text).collect();
        assert_eq!(buffer_after, buffer_before);

        terminal.process_input(b"done\r\n\x1b]133;D;0\x07");
        assert_eq!(terminal.command_zones.len(), 2);
        assert_eq!(
            terminal
                .zone_output_text(terminal.command_zones[1].id)
                .as_deref(),
            Some("start\nline2\nline3\nline4\ndone")
        );
    }

    #[test]
    fn undo_clear_completed_blocks_is_single_level_and_survives_an_empty_clear() {
        let mut terminal = TerminalState::new(40, 6);
        // Nothing stashed yet: undo is a no-op.
        assert_eq!(terminal.undo_clear_completed_blocks(), 0);

        emit_zone(&mut terminal, 0);
        assert_eq!(terminal.clear_completed_blocks(), 1);
        // A clear that removes nothing keeps the stash (anvil's reflexive
        // second Ctrl+Shift+K rule).
        assert_eq!(terminal.clear_completed_blocks(), 0);
        assert_eq!(terminal.undo_clear_completed_blocks(), 1);
        assert_eq!(terminal.command_zones.len(), 1);
        // Single-level: consumed by the first undo.
        assert_eq!(terminal.undo_clear_completed_blocks(), 0);
    }

    #[test]
    fn undo_clear_completed_blocks_waits_out_the_alt_screen() {
        let mut terminal = TerminalState::new(40, 6);
        emit_zone(&mut terminal, 0);
        assert_eq!(terminal.clear_completed_blocks(), 1);

        terminal.process_input(b"\x1b[?1049h");
        assert_eq!(terminal.undo_clear_completed_blocks(), 0);
        assert!(terminal.command_zones.is_empty());

        terminal.process_input(b"\x1b[?1049l");
        assert_eq!(terminal.undo_clear_completed_blocks(), 1);
        assert_eq!(terminal.command_zones.len(), 1);
    }

    #[test]
    fn undo_clear_completed_blocks_restores_finished_graphics() {
        let mut terminal = TerminalState::new(30, 8);
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07image old\r\n\x1b]133;C\x07\x1b_Gf=32,s=1,v=1,a=T,i=51;AQIDBA==\x1b\\\r\n\x1b]133;D;0\x07",
        );
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07image live\r\n\x1b]133;C\x07\x1b_Gf=32,s=1,v=1,a=T,i=52;BQYHCA==\x1b\\",
        );
        let stats_before = terminal.kitty_graphics.get_stats();
        let old_buffer_row = terminal.kitty_graphics.get_placements()[0].buffer_row;

        assert_eq!(terminal.clear_completed_blocks(), 1);
        assert_eq!(terminal.kitty_graphics.get_placements().len(), 1);
        assert!(terminal.kitty_graphics.get_image(51).is_none());

        assert_eq!(terminal.undo_clear_completed_blocks(), 1);

        let placements = terminal.kitty_graphics.get_placements();
        assert_eq!(placements.len(), 2);
        // The finished placement returns with its original absolute row and
        // its image data re-admitted against the memory budget; the live one
        // stays anchored to its (rebased) text.
        assert_eq!(placements[0].image_id, 51);
        assert_eq!(placements[0].buffer_row, old_buffer_row);
        assert_eq!(placements[1].image_id, 52);
        assert!(terminal.kitty_graphics.get_image(51).is_some());
        assert_eq!(terminal.kitty_graphics.image_count(), 2);
        assert_eq!(terminal.kitty_graphics.get_stats(), stats_before);
    }

    #[test]
    fn undo_clear_completed_blocks_trims_the_restored_prefix_to_the_scrollback_cap() {
        let mut terminal = TerminalState::new(40, 6);
        emit_zone(&mut terminal, 0);
        emit_zone(&mut terminal, 1);
        emit_zone(&mut terminal, 2);
        // Idle prompt: every row belongs to history, so the stash holds the
        // whole scrollback plus the blanked grid rows.
        let restored_rows = terminal.scrollback_len() + 6;
        let cap = 8;
        let trimmed = restored_rows - cap;
        let survivors: Vec<u64> = terminal
            .command_zones
            .iter()
            .filter(|zone| zone.prompt_start >= trimmed)
            .map(|zone| zone.id)
            .collect();
        assert!(!survivors.is_empty());

        assert_eq!(terminal.clear_completed_blocks(), 3);
        terminal.set_max_scrollback(cap);

        // All three zones come back, but rows beyond the cap are evicted from
        // the oldest (the restored prefix), flipping their zones to
        // rows_evicted exactly like an ordinary trim.
        assert_eq!(terminal.undo_clear_completed_blocks(), 3);
        assert_eq!(terminal.command_zones.len(), 3);
        assert_eq!(terminal.scrollback_len(), cap);
        for zone in &terminal.command_zones {
            assert_eq!(zone.rows_evicted, !survivors.contains(&zone.id));
        }
        let newest = terminal.command_zones.back().expect("newest zone");
        assert!(!newest.rows_evicted);
        assert!(buffer_row_text(&terminal, newest.prompt_start).contains("cmd2"));
    }

    #[test]
    fn undo_clear_completed_blocks_evicts_the_restored_prefix_at_the_zone_cap() {
        let mut terminal = TerminalState::new(40, 8);
        for index in 0..(MAX_COMMAND_ZONES + 4) {
            emit_zone(&mut terminal, index);
        }
        assert_eq!(terminal.command_zones.len(), MAX_COMMAND_ZONES);
        let front_id = terminal.command_zones[0].id;

        assert_eq!(terminal.clear_completed_blocks(), MAX_COMMAND_ZONES);
        for index in 0..4 {
            emit_zone(&mut terminal, MAX_COMMAND_ZONES + 4 + index);
        }
        assert_eq!(terminal.command_zones.len(), 4);

        // The combined history exceeds the cap by four: the four oldest
        // restored zones are evicted, the post-clear zones stay at the back.
        assert_eq!(
            terminal.undo_clear_completed_blocks(),
            MAX_COMMAND_ZONES - 4
        );
        assert_eq!(terminal.command_zones.len(), MAX_COMMAND_ZONES);
        assert_eq!(terminal.command_zones[0].id, front_id + 4);
        assert_eq!(
            terminal.command_zones.back().expect("newest zone").id,
            (MAX_COMMAND_ZONES + 8 - 1) as u64
        );
    }

    #[test]
    fn lookup_handles_id_gaps_and_retained_prefixes_after_undo() {
        let mut terminal = TerminalState::new(40, 8);
        for i in 0..7 {
            emit_zone(&mut terminal, i);
        }
        assert_eq!(terminal.clear_completed_blocks(), 7);
        terminal.next_zone_id = 20;
        for i in 20..25 {
            emit_zone(&mut terminal, i);
        }
        assert_eq!(terminal.undo_clear_completed_blocks(), 7);
        for id in (0..=25).chain([u64::MAX]) {
            let expected = (id < 7 || (20..25).contains(&id)).then_some(id);
            assert_eq!(terminal.zone_by_id(id).map(|zone| zone.id), expected);
        }
    }

    #[test]
    fn command_zones_are_enriched_at_both_push_sites() {
        let mut terminal = TerminalState::new(40, 8);
        // Full lifecycle (A/B/C/D): command captured, duration measured.
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07echo hi\r\n");
        terminal.process_input(b"\x1b]133;C\x07hi\r\n\x1b]133;D;0\x07");
        // Clean-prompt asynchronous output finalizes at the next A.
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07\r\nworker done\r\n");
        terminal.process_input(b"\x1b]133;A\x07");

        assert_eq!(terminal.command_zones.len(), 2);
        let full = &terminal.command_zones[0];
        assert_eq!(full.id, 0);
        assert_eq!(full.command.as_deref(), Some("echo hi"));
        assert!(full.duration_ms.is_some());
        assert!(full.finished_at_ms.is_some());
        assert_eq!(full.exit_code, Some(0));
        assert_eq!(
            full.completion_provenance,
            crate::block_mode::CompletionProvenance::ShellReported
        );
        assert!(!full.captured_output_evicted);

        let background = &terminal.command_zones[1];
        assert_eq!(background.id, 1);
        assert_eq!(background.command, None);
        assert_eq!(
            crate::block_mode::classify(background.command.as_deref(), background.exit_code),
            crate::block_mode::BlockOutcome::Background
        );
        assert_eq!(background.duration_ms, None);
        assert!(background.finished_at_ms.is_some());
        assert_eq!(background.exit_code, None);
        assert_eq!(
            background.completion_provenance,
            crate::block_mode::CompletionProvenance::BoundaryInferred
        );
        assert_eq!(
            background.captured_output.as_ref().map(|v| v.0.as_str()),
            Some("\nworker done\n")
        );
        assert!(!background.captured_output_evicted);
    }

    #[test]
    fn empty_prompt_enter_and_d_without_c_mint_no_zone() {
        // bash-preexec-style integrations emit `D` from precmd without a `C`
        // on every empty-prompt Enter. The rendered prompt must not be
        // scraped as the zone's command, and the zone must not surface as a
        // Failed block even when the previous command left a nonzero status.
        let mut terminal = TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07\r\n\x1b]133;D;1\x07");
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");

        assert!(terminal.command_zones.is_empty());
        assert!(terminal.take_completed_commands().is_empty());
    }

    #[test]
    fn scrollback_trim_shifts_rows_but_keeps_zone_identity() {
        const MAX: usize = 8;
        let mut terminal = TerminalState::new(20, 4);
        terminal.set_max_scrollback(MAX);
        emit_zone(&mut terminal, 0);
        emit_zone(&mut terminal, 1);
        let survivor = terminal.command_zones[1].clone();
        assert!(survivor
            .command
            .as_deref()
            .is_some_and(|c| c.contains("cmd1")));

        // Trim exactly past the first zone's prompt row.
        let fills = (MAX - terminal.scrollback_len()) + terminal.command_zones[0].prompt_start + 1;
        for _ in 0..fills {
            terminal.process_input(b"fill\r\n");
        }
        // DELIBERATE v3 semantic change: the trimmed zone keeps its entry
        // (v2 dropped it and this test pinned `zone_by_id(0).is_none()`).
        assert_eq!(terminal.command_zones.len(), 2);
        let shifted = &terminal.command_zones[1];
        // Identity and metadata are untouched; only the rows moved.
        assert_eq!(shifted.id, survivor.id);
        assert_eq!(shifted.command, survivor.command);
        assert_eq!(shifted.duration_ms, survivor.duration_ms);
        assert_eq!(shifted.finished_at_ms, survivor.finished_at_ms);
        assert!(shifted.prompt_start < survivor.prompt_start);
        assert!(!shifted.rows_evicted);
        // Id-keyed lookups survive the index shift; the trimmed id resolves
        // to a rows-evicted entry that still knows what it was.
        assert!(terminal.zone_by_id(survivor.id).is_some());
        let evicted = terminal.zone_by_id(0).expect("evicted entry retained");
        assert!(evicted.rows_evicted);
        assert!(evicted
            .command
            .as_deref()
            .is_some_and(|command| command.contains("cmd0")));
    }

    #[test]
    fn first_failed_zone_picks_the_oldest_failure() {
        let mut terminal = TerminalState::new(40, 8);
        // A D mark without a C mark is background output even if it carries a
        // raw non-zero status; failed navigation must skip it.
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07\x1b]133;D;9\x07");
        for exit in ["0", "2", "130", "0"] {
            terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n");
            terminal
                .process_input(format!("\x1b]133;C\x07out\r\n\x1b]133;D;{exit}\x07").as_bytes());
        }
        let failed = terminal.first_failed_zone().expect("two failures exist");
        assert_eq!(failed.exit_code, Some(2));
        assert_eq!(failed.id, 1);
    }

    #[test]
    fn zone_output_text_reads_one_zone_by_id() {
        let mut terminal = TerminalState::new(20, 6);
        emit_zone(&mut terminal, 0);
        emit_zone(&mut terminal, 1);
        let first_id = terminal.command_zones[0].id;
        assert_eq!(
            terminal.zone_output_text(first_id).as_deref(),
            Some("out\nout\nout")
        );
        assert_eq!(terminal.zone_output_text(999), None);
        // The capped variant reports the same text plus an (unset here)
        // truncation flag; the flag's mechanics are pinned on `rows_text`.
        assert_eq!(
            terminal.zone_output_text_capped(first_id),
            Some(("out\nout\nout".to_string(), false))
        );
        assert_eq!(terminal.zone_output_text_capped(999), None);
    }

    #[test]
    fn zone_output_snapshot_is_taken_at_d() {
        let mut terminal = TerminalState::new(20, 6);
        emit_zone(&mut terminal, 0);
        assert_eq!(
            terminal.command_zones[0].captured_output,
            Some(("out\nout\nout".to_string(), false))
        );
        assert_eq!(terminal.captured_output_bytes, "out\nout\nout".len());
        // D without C is ignored and therefore records no zone or snapshot.
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07\r\n\x1b]133;D;0\x07");
        terminal.process_input(b"\x1b]133;A\x07");
        assert_eq!(terminal.command_zones.len(), 1);
        assert_eq!(terminal.captured_output_bytes, "out\nout\nout".len());
    }

    #[test]
    fn zone_output_line_rows_count_hard_lines_but_not_soft_wraps() {
        let mut terminal = TerminalState::new(5, 8);
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07x\r\n\x1b]133;C\x07abcdef\r\ngh\r\n\x1b]133;D;0\x07",
        );
        let zone = terminal.command_zones.back().expect("completed block");
        let id = zone.id;
        let output_start = zone.output_start.expect("retained output rows");

        assert!(if output_start < terminal.scrollback.len() {
            terminal.scrollback[output_start].is_wrapped
        } else {
            terminal.vt.screen.grid.row_wrapped[output_start - terminal.scrollback.len()]
        });
        assert_eq!(terminal.zone_output_line_row(id, 0), None);
        assert_eq!(terminal.zone_output_line_row(id, 1), Some(output_start));
        assert_eq!(terminal.zone_output_line_row(id, 2), Some(output_start + 2));
        assert_eq!(terminal.zone_output_line_row(id, 3), None);
        assert_eq!(terminal.zone_output_line_row(u64::MAX, 1), None);

        // `abcdef` occupies two physical rows at width five. A match wholly
        // in the continuation lands there; a cross-wrap match lands on the
        // row containing its first character and is validated through row 2.
        assert_eq!(
            terminal.zone_output_match_row(id, 1, 5, 6),
            Some(output_start + 1)
        );
        assert_eq!(
            terminal.zone_output_match_row(id, 1, 4, 6),
            Some(output_start)
        );
        assert_eq!(
            terminal.zone_output_match_row(id, 2, 0, 2),
            Some(output_start + 2)
        );
        assert_eq!(terminal.zone_output_match_row(id, 1, 5, 7), None);
        assert_eq!(terminal.zone_output_match_row(id, 1, 6, 6), None);
        assert_eq!(terminal.zone_output_match_row(id, 0, 0, 1), None);
        assert_eq!(terminal.zone_output_match_row(u64::MAX, 1, 0, 1), None);

        terminal.command_zones.back_mut().unwrap().rows_evicted = true;
        assert_eq!(terminal.zone_output_line_row(id, 1), None);
        assert_eq!(terminal.zone_output_match_row(id, 1, 0, 1), None);
    }

    #[test]
    fn zone_output_match_row_reaches_a_match_beyond_200_characters() {
        let mut terminal = TerminalState::new(20, 40);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07x\r\n\x1b]133;C\x07");
        let output = format!("{}needle\r\n", "x".repeat(250));
        terminal.process_input(output.as_bytes());
        terminal.process_input(b"\x1b]133;D;0\x07");
        let zone = terminal.command_zones.back().expect("completed block");
        let output_start = zone.output_start.expect("retained output rows");

        assert_eq!(
            terminal.zone_output_match_row(zone.id, 1, 250, 256),
            Some(output_start + 12)
        );
    }

    #[test]
    fn snapshot_budget_evicts_oldest_snapshots_but_keeps_zone_entries() {
        let mut terminal = TerminalState::new(20, 6);
        for i in 0..3 {
            emit_zone(&mut terminal, i);
        }
        let per_zone = "out\nout\nout".len();
        assert_eq!(terminal.captured_output_bytes, 3 * per_zone);
        let ids: Vec<u64> = terminal.command_zones.iter().map(|zone| zone.id).collect();

        // Force a budget that fits one snapshot: the two OLDEST lose theirs
        // (entries retained), the newest keeps its own.
        terminal.enforce_captured_output_budget(per_zone);
        assert_eq!(terminal.command_zones.len(), 3);
        assert!(terminal.command_zones[0].captured_output.is_none());
        assert!(terminal.command_zones[1].captured_output.is_none());
        assert!(terminal.command_zones[2].captured_output.is_some());
        assert!(terminal.command_zones[0].captured_output_evicted);
        assert!(terminal.command_zones[1].captured_output_evicted);
        assert!(!terminal.command_zones[2].captured_output_evicted);
        assert_eq!(terminal.captured_output_bytes, per_zone);

        // A zone that lost its snapshot but still has rows in scrollback
        // falls back to live extraction.
        assert_eq!(
            terminal.zone_output_text(ids[0]).as_deref(),
            Some("out\nout\nout")
        );
        assert_eq!(
            terminal.zone_output_export_capped(ids[0]),
            Some(ZoneOutputExport::Available {
                text: "out\nout\nout".to_string(),
                truncated: false,
            })
        );

        // The newest zone's snapshot survives even an impossible budget (a
        // fresh snapshot always fits the real 8 MiB budget: one snapshot is
        // capped at 1 MiB).
        terminal.enforce_captured_output_budget(0);
        assert!(terminal.command_zones[2].captured_output.is_some());
    }

    #[test]
    fn export_output_distinguishes_empty_from_evicted_and_unavailable() {
        let mut terminal = TerminalState::new(20, 4);
        terminal.set_max_scrollback(6);

        emit_zone(&mut terminal, 0);
        let output_id = terminal.command_zones[0].id;

        // A full C/D lifecycle with no bytes between the marks is genuinely
        // empty: there was never a non-blank snapshot to lose.
        terminal.process_input(b"\x1b]133;A\x07\x1b]133;B\x07");
        terminal.process_input(b"$ true\r\n\x1b]133;C\x07\x1b]133;D;0\x07");
        let empty_id = terminal.command_zones[1].id;
        assert_eq!(terminal.command_zones[1].captured_output, None);
        assert!(!terminal.command_zones[1].captured_output_evicted);
        assert_eq!(
            terminal.zone_output_export_capped(empty_id),
            Some(ZoneOutputExport::Empty)
        );

        // Row trimming alone does not claim snapshot eviction, and the
        // retained snapshot remains available after all live rows vanish.
        for _ in 0..30 {
            terminal.process_input(b"fill\r\n");
        }
        assert!(terminal.command_zones[0].rows_evicted);
        assert!(!terminal.command_zones[0].captured_output_evicted);
        assert!(matches!(
            terminal.zone_output_export_capped(output_id),
            Some(ZoneOutputExport::Available { .. })
        ));

        // Only an actual budget eviction flips the bit. With both the
        // snapshot and live rows gone, export can now report Unavailable
        // without confusing it with the truly empty zone above.
        terminal.enforce_captured_output_budget(0);
        assert!(terminal.command_zones[0].captured_output_evicted);
        assert_eq!(
            terminal.zone_output_export_capped(output_id),
            Some(ZoneOutputExport::Unavailable)
        );
        assert_eq!(
            terminal.zone_output_export_capped(empty_id),
            Some(ZoneOutputExport::Empty)
        );
        assert_eq!(terminal.zone_output_export_capped(u64::MAX), None);
    }

    #[test]
    fn zone_cap_eviction_releases_snapshot_bytes() {
        let mut terminal = TerminalState::new(20, 4);
        let per_zone = "out\nout\nout".len();
        for i in 0..257 {
            emit_zone(&mut terminal, i);
        }
        // The 256-entry deque cap evicted the oldest zone WITH its snapshot
        // bytes — the budget counter must not leak.
        assert_eq!(terminal.command_zones.len(), 256);
        let with_snapshot = terminal
            .command_zones
            .iter()
            .filter(|zone| zone.captured_output.is_some())
            .count();
        assert_eq!(terminal.captured_output_bytes, with_snapshot * per_zone);
    }

    #[test]
    fn a_new_prompt_finalizes_a_running_zone_whose_d_never_arrived() {
        let mut terminal = TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07make\r\n");
        terminal.process_input(b"\x1b]133;C\x07building\r\n");
        assert!(terminal.is_command_running());

        // `D` is lost (killed shell integration, alt-screen exit): the next
        // prompt closes the zone as honestly Unknown instead of leaving the
        // accent "running" stripe pinned forever.
        terminal.process_input(b"\x1b]133;A\x07$ ");
        assert!(!terminal.is_command_running());
        assert_eq!(terminal.command_zones.len(), 1);
        let zone = &terminal.command_zones[0];
        assert_eq!(zone.command.as_deref(), Some("make"));
        assert_eq!(zone.exit_code, None);
        // Nothing is invented: no fake duration, no fake finish instant.
        assert_eq!(zone.duration_ms, None);
        assert_eq!(zone.finished_at_ms, None);
        assert_eq!(
            zone.completion_provenance,
            crate::block_mode::CompletionProvenance::BoundaryInferred
        );
        // The Unknown badge (`?`) is exactly what an unreported exit shows.
        assert_eq!(
            crate::block_mode::classify(zone.command.as_deref(), zone.exit_code),
            crate::block_mode::BlockOutcome::Unknown
        );
        // Its output up to the new prompt row was still snapshotted.
        assert_eq!(zone.captured_output, Some(("building".to_string(), false)));
        // A tagged event releases a strictly correlated Agent wait, while
        // persistence and notifications filter it as non-shell evidence.
        let inferred = terminal.take_completed_commands();
        assert_eq!(inferred.len(), 1);
        assert_eq!(inferred[0].exit_code, None);
        assert_eq!(
            inferred[0].completion_provenance,
            crate::block_mode::CompletionProvenance::BoundaryInferred
        );

        // The new lifecycle records cleanly after the forced close.
        terminal.process_input(b"\x1b]133;B\x07echo hi\r\n");
        terminal.process_input(b"\x1b]133;C\x07hi\r\n\x1b]133;D;0\x07");
        assert_eq!(terminal.command_zones.len(), 2);
        assert_eq!(
            terminal.command_zones[1].command.as_deref(),
            Some("echo hi")
        );
        assert_eq!(terminal.command_zones[1].exit_code, Some(0));
        assert_eq!(terminal.take_completed_commands().len(), 1);
    }

    #[test]
    fn a_new_prompt_discards_a_half_typed_prompt_without_a_zone() {
        // `B` seen but no `C`: the command never ran — `CommandStarted` is
        // the RESTING state of every idle prompt (B fires at prompt-end),
        // so it must be silently discarded, never finalized into a zone.
        let mut terminal = TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        terminal.note_user_input(b"half-typed");
        terminal.process_input(b"half-typed");
        terminal.process_input(b"\r\n\x1b]133;A\x07$ ");
        assert!(terminal.command_zones.is_empty());
        assert!(terminal.take_completed_commands().is_empty());
        // A bare abandoned prompt (`A` with no `B`) spawns nothing either.
        terminal.process_input(b"\x1b]133;A\x07$ ");
        assert!(terminal.command_zones.is_empty());
    }

    #[test]
    fn clean_prompt_async_output_becomes_one_background_zone_at_next_a() {
        let mut terminal = TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07notice");
        // A D without C is ignored and must neither consume the pending text
        // nor lend its status to the eventual background block.
        terminal.process_input(b"\x1b]133;D;17\x07\x1b]133;A\x07$ \x1b]133;B\x07");

        assert_eq!(terminal.command_zones.len(), 1);
        let zone = &terminal.command_zones[0];
        assert_eq!(zone.command, None);
        assert_eq!(zone.exit_code, None);
        assert_eq!(zone.duration_ms, None);
        assert_eq!(
            zone.completion_provenance,
            crate::block_mode::CompletionProvenance::BoundaryInferred
        );
        assert_eq!(zone.output_start_col, 2);
        assert_eq!(
            terminal.zone_output_text(zone.id).as_deref(),
            Some("notice")
        );
        let range = terminal
            .finished_output_range(zone.id)
            .expect("background keeps exact live provenance");
        assert_eq!(range.start.col, 2);
        assert_eq!(range.end.col, 8);
        assert!(terminal.take_completed_commands().is_empty());
    }

    #[test]
    fn background_snapshot_preserves_real_indentation_and_trailing_line() {
        let mut terminal = TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07  indented\r\n");
        terminal.process_input(b"\x1b]133;A\x07");

        let zone = terminal.command_zones.back().expect("background block");
        assert_eq!(
            zone.captured_output.as_ref().map(|entry| entry.0.as_str()),
            Some("  indented\n")
        );
        assert_eq!(
            terminal.zone_output_text(zone.id).as_deref(),
            Some("  indented\n")
        );
    }

    #[test]
    fn background_provenance_stops_at_last_recorded_cell_before_later_a() {
        let mut terminal = TerminalState::new(20, 6);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07notice\r\n");
        terminal.process_input(b"\r\n\x1b]133;A\x07");
        let zone = terminal.command_zones.back().expect("background block");
        let range = terminal
            .finished_output_range(zone.id)
            .expect("exact background range");
        assert_eq!(range.start.col, 2);
        assert_eq!(range.end.col, 8);
        assert_eq!(range.start.row, range.end.row);

        let mut tainted = TerminalState::new(20, 6);
        tainted.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07notice");
        tainted.note_user_input(b"typed");
        tainted.process_input(b"typed\r\n\x1b]133;A\x07");
        let zone = tainted
            .command_zones
            .back()
            .expect("frozen background block");
        let range = tainted
            .finished_output_range(zone.id)
            .expect("later echo cannot extend background provenance");
        assert_eq!(range.start.col, 2);
        assert_eq!(range.end.col, 8);
    }

    #[test]
    fn background_capture_tracks_carriage_return_before_its_first_column() {
        let mut terminal = TerminalState::new(20, 4);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07foo\rbar");
        terminal.process_input(b"\x1b]133;A\x07");

        let zone = &terminal.command_zones[0];
        assert_eq!(zone.output_start_col, 0);
        assert_eq!(terminal.zone_output_text(zone.id).as_deref(), Some("bar"));
    }

    #[test]
    fn evicted_background_snapshot_never_falls_back_to_stale_grid_cells() {
        let mut terminal = TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07foo\rbar");
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07echo ok\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07",
        );

        let background_id = terminal.command_zones[0].id;
        assert_eq!(
            terminal.zone_output_text(background_id).as_deref(),
            Some("bar")
        );
        assert!(!terminal.command_zones[0].rows_evicted);

        // The newest command snapshot is exempt, so a zero test budget
        // evicts the older background snapshot while its grid rows remain.
        terminal.enforce_captured_output_budget(0);
        assert!(terminal.command_zones[0].captured_output_evicted);
        assert_eq!(terminal.zone_output_text_capped(background_id), None);
        assert_eq!(
            terminal.zone_output_export_capped(background_id),
            Some(ZoneOutputExport::Unavailable)
        );
    }

    #[test]
    fn local_input_freezes_prior_async_output_and_excludes_later_echo() {
        let mut terminal = TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07\r\nasync one\r\n");
        terminal.note_user_input(b"typed");
        terminal.process_input(b"typed\r\ncompletion text\r\n\x1b]133;A\x07");

        assert_eq!(terminal.command_zones.len(), 1);
        let zone = &terminal.command_zones[0];
        assert_eq!(
            terminal.zone_output_text(zone.id).as_deref(),
            Some("\nasync one\n")
        );

        // If the editor was already dirty before output arrived, none of it
        // is split away from the live prompt.
        terminal.process_input(b"$ \x1b]133;B\x07");
        terminal.note_user_input(b"x");
        terminal.process_input(b"x\r\nnot background\r\n\x1b]133;A\x07");
        assert_eq!(terminal.command_zones.len(), 1);
    }

    #[test]
    fn blank_control_redraw_and_alt_screen_output_mint_no_background_zone() {
        let mut terminal = TerminalState::new(30, 6);
        terminal.process_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07\r\n   \r\n\x1b[0m\x1b[2J\x1b[H\x1b]133;A\x07$ \x1b]133;B\x07",
        );
        assert!(terminal.command_zones.is_empty());

        terminal.process_input(b"\x1b[?1049hvisible only in alt\x1b[?1049l\x1b]133;A\x07");
        assert!(terminal.command_zones.is_empty());

        terminal.process_input(b"$ \x1b]133;B\x07\x1bPsecret\x07LEAK\x1b\\\x1b]133;A\x07");
        assert!(terminal.command_zones.is_empty());
    }

    #[test]
    fn erased_or_invalid_idle_bytes_do_not_invent_visible_background_text() {
        let mut terminal = TerminalState::new(30, 6);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07x\r\x1b[1K\x1b]133;A\x07");
        assert!(terminal.command_zones.is_empty());

        terminal.process_input(b"$ \x1b]133;B\x07ok");
        terminal.process_input(b"\xff");
        terminal.process_input(b"\x1b]133;A\x07");
        let zone = terminal.command_zones.back().expect("visible ok block");
        assert_eq!(
            zone.captured_output.as_ref().map(|entry| entry.0.as_str()),
            Some("ok")
        );
        assert!(zone.captured_output.as_ref().is_some_and(|entry| entry.1));

        terminal.process_input(b"$ \x1b]133;B\x07ok\x1b\xff[2Jevil\x1b]133;A\x07");
        let zone = terminal.command_zones.back().expect("literal suffix block");
        assert_eq!(
            zone.captured_output.as_ref().map(|entry| entry.0.as_str()),
            Some("ok[2Jevil")
        );
        assert!(zone.captured_output.as_ref().is_some_and(|entry| entry.1));

        terminal.process_input(b"$ \x1b]133;B\x07ok\xe2\x80\xae\x1b]133;A\x07");
        let zone = terminal.command_zones.back().expect("visible safe block");
        assert_eq!(
            zone.captured_output.as_ref().map(|entry| entry.0.as_str()),
            Some("ok")
        );
        let zone_count = terminal.command_zones.len();
        terminal.process_input(b"$ \x1b]133;B\x07\xe2\x80\xae\x1b]133;A\x07");
        assert_eq!(terminal.command_zones.len(), zone_count);
    }

    #[test]
    fn background_snapshot_preserves_character_erasure_after_repainting() {
        for (output, expected) in [
            ("abc\r\x1b[2X", "  c"),
            ("abc\r\x1b[2XZ", "Z c"),
            ("界abc\r\x1b[1C\x1b[X", "  abc"),
            ("a界bc\r\x1b[2X", "   bc"),
        ] {
            for split in 0..=output.len() {
                let mut terminal = TerminalState::new(40, 8);
                terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07\r\n");
                terminal.process_input(&output.as_bytes()[..split]);
                terminal.process_input(&output.as_bytes()[split..]);
                let live: String = terminal.vt.screen.grid[1]
                    .iter()
                    .filter(|cell| !cell.flags.wide_continuation())
                    .map(|cell| cell.character)
                    .collect();
                assert_eq!(live.trim_end(), expected);
                terminal.process_input(b"\x1b]133;A\x07");
                let zone = terminal.command_zones.back().expect("background block");
                assert_eq!(zone.captured_output, Some((format!("\n{expected}"), false)));
            }
        }
    }

    #[test]
    fn bulk_row_edits_preserve_pending_wrap() {
        for text in ["abcdefgh", "abcdef界"] {
            for command in ['@', 'P', 'K', 'X'] {
                let mut terminal = TerminalState::new(8, 8);
                terminal.process_batch(text.as_bytes());
                assert!(terminal.vt.screen.pending_wrap);
                let cursor = terminal.get_cursor_pos();
                terminal.process_batch(format!("\x1b[{command}").as_bytes());
                assert!(terminal.vt.screen.pending_wrap);
                assert_eq!(terminal.get_cursor_pos(), cursor);
                terminal.process_batch(b"Z");
                assert_eq!(terminal.get_cursor_pos(), (1, 1));
                assert!(terminal.vt.screen.grid.row_wrapped[0]);
                assert_eq!(terminal.vt.screen.grid.get(1, 0).character, 'Z');
            }
        }
    }

    #[test]
    fn bulk_row_edits_match_serial_cells_metadata_and_cache() {
        // Original Frost boundary rule, kept separate from the shared editor.
        fn blank_reference_pair(line: &mut [TerminalCell], col: usize, blank: TerminalCell) {
            if col > 0
                && line
                    .get(col)
                    .is_some_and(|cell| cell.flags.wide_continuation())
            {
                line[col - 1] = blank;
                line[col] = blank;
            } else if col + 1 < line.len() && line[col].flags.wide() {
                line[col] = blank;
                line[col + 1] = blank;
            } else if col > 0 && line[col - 1].flags.wide() {
                line[col - 1] = blank;
                if let Some(cell) = line.get_mut(col) {
                    *cell = blank;
                }
            }
        }

        for cols in [8, 12, 40] {
            for text in ["ab界cd", "界界界界", "abcdefghijklmnop"] {
                for column in [0, 1, 3, cols - 1] {
                    for count in [0, 1, 2, cols / 2, cols, 65535] {
                        for command in ['@', 'P'] {
                            let setup = format!(
                                "\x1b[1;3;4;38;5;121m\x1b]8;;https://example.test\x07{text}\x1b]8;;\x07\r\x1b[{}G\x1b[48;2;5;6;7m",
                                column + 1
                            );
                            let sequence = format!("\x1b[{count}{command}");
                            for split in 0..=sequence.len() {
                                let mut actual = TerminalState::new(cols, 8);
                                let mut expected = TerminalState::new(cols, 8);
                                actual.process_batch(setup.as_bytes());
                                expected.process_batch(setup.as_bytes());
                                let row = actual.vt.screen.cursor_row;
                                let row_id = actual.vt.screen.grid.raw_row_id(row);
                                let wraps = actual.vt.screen.grid.row_wrapped.to_vec();
                                let cursor = actual.get_cursor_pos();
                                let pending_wrap = actual.vt.screen.pending_wrap;
                                // Prime the visible cache before changing cells.
                                let _ = actual.get_visible_cells();
                                let before_version = actual.grid_version;
                                let n = count.max(1).min(cols - column);
                                let blank = expected.create_blank_cell();
                                blank_reference_pair(
                                    &mut expected.vt.screen.grid[row],
                                    column,
                                    blank,
                                );
                                if command == '@' {
                                    for _ in 0..n {
                                        expected
                                            .vt
                                            .screen
                                            .grid
                                            .insert_cell_in_row(row, column, blank);
                                    }
                                    if expected.vt.screen.grid[row][cols - 1].flags.wide() {
                                        expected.vt.screen.grid[row][cols - 1] = blank;
                                    }
                                } else {
                                    blank_reference_pair(
                                        &mut expected.vt.screen.grid[row],
                                        column + n,
                                        blank,
                                    );
                                    for _ in 0..n {
                                        expected.vt.screen.grid.remove_cell_from_row(row, column);
                                        *expected.vt.screen.grid.get_mut(row, cols - 1) = blank;
                                    }
                                }
                                actual.process_batch(&sequence.as_bytes()[..split]);
                                actual.process_batch(&sequence.as_bytes()[split..]);
                                assert_eq!(actual.vt.screen.grid.to_vec(), expected.vt.screen.grid.to_vec(),
                                    "cols={cols} text={text:?} col={column} count={count} command={command} split={split}");
                                assert_eq!(
                                    actual.get_visible_cells().as_ref(),
                                    &expected.vt.screen.grid.to_vec()
                                );
                                assert!(actual.row_versions[row] > before_version);
                                assert_eq!(actual.vt.screen.grid.raw_row_id(row), row_id);
                                assert_eq!(actual.vt.screen.grid.row_wrapped.as_slice(), wraps);
                                assert_eq!(actual.get_cursor_pos(), cursor);
                                assert_eq!(actual.vt.screen.pending_wrap, pending_wrap);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn background_snapshot_preserves_row_insertions_and_deletions() {
        for cols in [8, 12, 40] {
            for text in [
                "abcdefgh",
                "界abcd",
                "a界bcd",
                "ab界cd",
                "abcd界",
                "abcdef界",
            ] {
                for col in 0..8 {
                    for count in ["", "0", "1", "2", "4", "99999"] {
                        for command in ['P', '@'] {
                            let output = format!("{text}\r\x1b[{}G\x1b[{count}{command}Z", col + 1);
                            for split in 0..=output.len() {
                                let mut terminal = TerminalState::new(cols, 8);
                                terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07\r\n");
                                terminal.process_input(&output.as_bytes()[..split]);
                                terminal.process_input(&output.as_bytes()[split..]);
                                let live: String = terminal.vt.screen.grid[1]
                                    .iter()
                                    .filter(|cell| !cell.flags.wide_continuation())
                                    .map(|cell| cell.character)
                                    .collect();
                                terminal.process_input(b"\x1b]133;A\x07");
                                let zone = terminal.command_zones.back().expect("background block");
                                let (snapshot, truncated) = zone.captured_output.as_ref().unwrap();
                                assert_eq!(
                                    snapshot.trim_end(),
                                    format!("\n{}", live.trim_end()),
                                    "cols={cols} output={output:?} split={split}"
                                );
                                assert!(!truncated);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn background_snapshot_keeps_unedited_logical_lines_and_pre_output_resize_exact() {
        let mut terminal = TerminalState::new(8, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        terminal.on_resize(12, 8);
        terminal.process_input(b"\r\nabcdefghijklmnop");
        terminal.process_input(b"\x1b]133;A\x07");
        let zone = terminal.command_zones.back().expect("background block");
        assert_eq!(
            terminal.zone_output_text_capped(zone.id),
            Some(("\nabcdefghijklmnop".into(), false))
        );
    }

    #[test]
    fn background_snapshot_marks_prompt_tail_row_edits_as_inexact() {
        for command in ['P', '@'] {
            let mut terminal = TerminalState::new(12, 8);
            terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07abc");
            terminal.process_input(format!("\r\x1b[{command}Z").as_bytes());
            terminal.process_input(b"\x1b]133;A\x07");
            let zone = terminal.command_zones.back().expect("background block");
            assert!(terminal.zone_output_text_capped(zone.id).unwrap().1);
        }
    }

    #[test]
    fn background_snapshot_marks_wrapped_row_edits_as_inexact() {
        for command in ['P', '@'] {
            let mut terminal = TerminalState::new(8, 8);
            terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07\r\nabcdefghijk");
            terminal.process_input(format!("\r\x1b[{command}Z").as_bytes());
            terminal.process_input(b"\x1b]133;A\x07");
            let zone = terminal.command_zones.back().expect("background block");
            assert!(zone.captured_output.as_ref().unwrap().1);
            assert!(terminal.zone_output_text_capped(zone.id).unwrap().1);
        }
    }

    #[test]
    fn background_snapshot_marks_column_reflow_as_inexact() {
        let mut terminal = TerminalState::new(8, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07\r\nabcdef\r\x1b[2@");
        terminal.on_resize(12, 8);
        terminal.process_input(b"\x1b]133;A\x07");
        let zone = terminal.command_zones.back().expect("background block");
        assert!(zone.captured_output.as_ref().unwrap().1);
        assert!(terminal.zone_output_text_capped(zone.id).unwrap().1);
    }

    #[test]
    fn background_output_survives_scrollback_trim_as_a_bounded_snapshot() {
        let mut terminal = TerminalState::new(12, 2);
        terminal.set_max_scrollback(3);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        for index in 0..12 {
            terminal.process_input(format!("\r\nline-{index:02}").as_bytes());
        }
        terminal.process_input(b"\r\n\x1b]133;A\x07");

        let zone = &terminal.command_zones[0];
        let (output, truncated) = terminal.zone_output_text_capped(zone.id).unwrap();
        assert!(!truncated, "raw capture is independent from scrollback");
        assert!(zone.rows_evicted);
        assert_eq!(terminal.finished_output_range(zone.id), None);
        assert!(!terminal.finished_output_provenance.contains_key(&zone.id));
        assert!(output.contains("line-00"), "retained head: {output:?}");
        assert!(output.contains("line-11"), "retained tail: {output:?}");
        assert!(output.len() <= TerminalState::ZONE_OUTPUT_CAP_BYTES);
    }

    #[test]
    fn control_only_scrolling_cannot_erase_pending_background_output() {
        let mut terminal = TerminalState::new(12, 2);
        terminal.set_max_scrollback(2);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07visible");
        for _ in 0..12 {
            terminal.process_input(b"\r\n");
        }
        terminal.process_input(b"\x1b]133;A\x07");

        let zone = &terminal.command_zones[0];
        assert!(zone.rows_evicted);
        let expected = format!("visible{}", "\n".repeat(12));
        assert_eq!(
            terminal.zone_output_text(zone.id).as_deref(),
            Some(expected.as_str())
        );
    }

    #[test]
    fn background_snapshot_survives_resize_before_prompt_boundary() {
        let mut terminal = TerminalState::new(24, 4);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07\r\nresize-safe output");
        terminal.on_resize(12, 4);
        assert!(terminal.normalize_scrollback_width());
        terminal.process_input(b"\r\nafter resize");
        terminal.process_input(b"\r\n\x1b]133;A\x07");

        let zone = &terminal.command_zones[0];
        let output = terminal.zone_output_text(zone.id).unwrap();
        assert!(
            output.contains("resize-safe output"),
            "resized background output: {output:?}"
        );
        assert!(
            output.contains("after resize"),
            "continued output: {output:?}"
        );
    }

    #[test]
    fn idle_background_raw_ring_retains_only_the_newest_eight_mib() {
        let limit = TerminalState::IDLE_BACKGROUND_CAPTURE_BYTES;
        let mut pending = IdleBackgroundOutput::new(0, 0, 80);
        pending.append(&vec![b'a'; limit], limit);
        pending.append(b"tail", limit);

        let raw = pending.raw_bytes();
        assert_eq!(pending.raw_len, limit);
        assert_eq!(raw.len(), limit);
        assert!(pending.raw_truncated);
        assert_eq!(&raw[limit - 4..], b"tail");
        assert!(raw[..limit - 4].iter().all(|byte| *byte == b'a'));
    }

    #[test]
    fn idle_background_ring_excludes_private_control_string_payloads() {
        let mut pending = IdleBackgroundOutput::new(0, 0, 80);
        pending.append(b"visible", 32);
        pending.append(b"\x1b_Gsecret-base64\x1b\\", 32);
        pending.append(b" tail", 32);

        assert_eq!(pending.raw_bytes(), b"visible tail");
        assert!(!pending.raw_truncated);
    }

    #[test]
    fn idle_background_ring_bounds_chunk_metadata_for_mixed_tokens() {
        let limit = 64 * 1024;
        let mut pending = IdleBackgroundOutput::new(0, 0, 80);
        for _ in 0..limit / 2 {
            pending.append(b"a", limit);
            pending.append(b"\r", limit);
        }

        assert_eq!(pending.raw_len, limit);
        assert!(pending.raw_chunks.len() <= limit.div_ceil(IdleBackgroundOutput::CHUNK_BYTES));
        assert_eq!(pending.raw_bytes().len(), limit);
    }

    #[test]
    fn typeahead_before_the_next_b_keeps_that_prompt_dirty() {
        let mut terminal = TerminalState::new(40, 6);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n\x1b]133;C\x07running\r\n");
        terminal.note_user_input(b"queued");
        terminal.process_input(b"\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(
            terminal.agent_prompt_status(),
            AgentPromptStatus::InputNotEmpty
        );

        terminal.process_input(b"queued\r\nlate echo\r\n\x1b]133;A\x07");
        assert_eq!(
            terminal.command_zones.len(),
            1,
            "only the real command block"
        );
    }

    #[test]
    fn same_write_submit_tail_taints_next_prompt_but_plain_enter_does_not() {
        let mut terminal = TerminalState::new(40, 6);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        terminal.note_user_input(b"cmd\rqueued");
        terminal.process_input(b"cmd\rqueued\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07");
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(
            terminal.agent_prompt_status(),
            AgentPromptStatus::InputNotEmpty
        );
        terminal.process_input(b"queued\r\n\x1b]133;A\x07");
        assert_eq!(terminal.command_zones.len(), 1);

        let mut plain_enter = TerminalState::new(40, 6);
        plain_enter.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        plain_enter.note_user_input(b"cmd\r");
        plain_enter.process_input(b"cmd\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07");
        plain_enter.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(plain_enter.agent_prompt_status(), AgentPromptStatus::Ready);
    }

    #[test]
    fn prompt_redraw_carries_dirty_edit_but_ctrl_c_starts_clean() {
        let mut redraw = TerminalState::new(40, 6);
        redraw.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        redraw.note_user_input(b"x");
        redraw.process_input(b"x");
        redraw.process_input(b"\x1b[2J\x1b[H\x1b]133;A\x07$ \x1b]133;B\x07x");
        assert_eq!(
            redraw.agent_prompt_status(),
            AgentPromptStatus::InputNotEmpty
        );
        redraw.process_input(b"\x1b]133;A\x07");
        assert!(redraw.command_zones.is_empty());

        let mut cancelled = TerminalState::new(40, 6);
        cancelled.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        cancelled.note_user_input(b"x");
        cancelled.process_input(b"x");
        cancelled.note_user_input(b"\x03");
        cancelled.process_input(b"^C\r\n\x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(cancelled.agent_prompt_status(), AgentPromptStatus::Ready);
        assert!(cancelled.command_zones.is_empty());
    }

    #[test]
    fn one_background_snapshot_never_exceeds_the_one_mib_cap() {
        let mut terminal = TerminalState::new(1024, 4);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        let output = vec![b'x'; TerminalState::ZONE_OUTPUT_CAP_BYTES + 2048];
        terminal.process_input(&output);
        terminal.process_input(b"\x1b]133;A\x07");

        let zone = &terminal.command_zones[0];
        let (captured, truncated) = zone.captured_output.as_ref().unwrap();
        assert!(truncated);
        assert!(captured.len() <= TerminalState::ZONE_OUTPUT_CAP_BYTES);
        assert_eq!(terminal.captured_output_bytes, captured.len());
    }

    #[test]
    fn idle_prompt_redraws_mint_no_zones() {
        // readline's ctrl+l (or fish re-running fish_prompt on SIGWINCH)
        // re-emits the prompt's embedded `A`/`B` marks on every repaint —
        // often after a \x1b[2J\x1b[H clear, so the marks land on rows at or
        // BEFORE earlier ones. None of these repaints ran a command; none
        // may mint a zone (empirically pre-fix: 5 redraws → 5 junk zones,
        // with non-monotonic prompt_start rows breaking spans' sorted
        // assumption).
        let mut terminal = TerminalState::new(40, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        for _ in 0..5 {
            terminal.process_input(b"\x1b[2J\x1b[H\x1b]133;A\x07$ \x1b]133;B\x07");
        }
        assert!(terminal.command_zones.is_empty());
        assert!(terminal.take_completed_commands().is_empty());
        assert!(!terminal.is_command_running());
        // The prompt is still live for the next real command.
        terminal.process_input(b"echo hi\r\n\x1b]133;C\x07hi\r\n\x1b]133;D;0\x07");
        assert_eq!(terminal.command_zones.len(), 1);
        assert_eq!(
            terminal.command_zones[0].command.as_deref(),
            Some("echo hi")
        );
        assert_eq!(terminal.command_zones[0].exit_code, Some(0));
    }

    #[test]
    fn set_max_scrollback_shrink_realigns_command_zones() {
        let mut terminal = TerminalState::new(20, 4);
        for _ in 0..12 {
            terminal.process_input(b"fill\r\n");
        }
        emit_zone(&mut terminal, 7);
        assert_eq!(terminal.command_zones.len(), 1);

        terminal.set_max_scrollback(6);

        assert_eq!(terminal.command_zones.len(), 1);
        let row = terminal.command_zones[0].prompt_start;
        assert!(
            buffer_row_text(&terminal, row).starts_with("$ cmd7"),
            "zone anchors {:?}",
            buffer_row_text(&terminal, row)
        );
    }

    #[test]
    fn last_command_output_text_returns_trimmed_output_lines() {
        let mut terminal = TerminalState::new(20, 6);
        assert_eq!(terminal.last_command_output_text(), None);

        emit_zone(&mut terminal, 0);
        assert_eq!(
            terminal.last_command_output_text().as_deref(),
            Some("out\nout\nout")
        );

        // A newer command's output supersedes the previous zone.
        terminal.process_input(b"\x1b]133;A\x07\x1b]133;B\x07");
        terminal.process_input(b"$ true\r\n");
        terminal.process_input(b"\x1b]133;C\x07final line\r\n\x1b]133;D;0\x07");
        assert_eq!(
            terminal.last_command_output_text().as_deref(),
            Some("final line")
        );
    }

    #[test]
    fn last_command_output_survives_scrollback_trim_via_snapshot() {
        // DELIBERATE v3 semantic change: v2 pinned that a trimmed zone's
        // output disappears; the snapshot taken at `D` now keeps answering.
        let mut terminal = TerminalState::new(20, 4);
        terminal.set_max_scrollback(6);
        emit_zone(&mut terminal, 0);
        for _ in 0..30 {
            terminal.process_input(b"fill\r\n");
        }
        assert!(terminal.command_zones[0].rows_evicted);
        assert_eq!(
            terminal.last_command_output_text().as_deref(),
            Some("out\nout\nout")
        );
        // Once the budget also evicts the snapshot, nothing is left to read.
        terminal.command_zones[0].captured_output = None;
        assert_eq!(terminal.last_command_output_text(), None);
    }

    #[test]
    fn prompt_jumps_walk_history_and_return_to_live_view() {
        let mut terminal = TerminalState::new(20, 4);
        for i in 0..6 {
            emit_zone(&mut terminal, i);
        }
        let history = terminal.scrollback_len();
        let prompts: Vec<usize> = terminal
            .command_zones
            .iter()
            .map(|zone| zone.prompt_start)
            .collect();
        assert!(prompts.len() >= 4);

        // At the live view, "next prompt" has nowhere to go.
        assert!(!terminal.jump_to_next_prompt());

        // Walking up visits each prompt in scrollback, newest first, landing
        // the prompt row exactly at the top of the viewport.
        let mut visited = Vec::new();
        while terminal.jump_to_prev_prompt() {
            visited.push(terminal.viewport_absolute_start());
        }
        let mut expected: Vec<usize> = prompts.iter().copied().filter(|&r| r < history).collect();
        expected.reverse();
        assert_eq!(visited, expected);

        // Walking down visits them in order and ends back at the live view.
        let mut down = Vec::new();
        while terminal.jump_to_next_prompt() {
            down.push(terminal.viewport_absolute_start());
        }
        let mut expected_down: Vec<usize> = expected.iter().rev().skip(1).copied().collect();
        expected_down.push(history);
        assert_eq!(down, expected_down);
        assert_eq!(terminal.scroll_offset, 0);
    }

    // --- click-to-place-cursor --------------------------------------------
    //
    // The arithmetic lives in `jterm_core::click_cursor`; what these pin is the
    // terminal's half of the contract — which cells count as the editable span,
    // and which states refuse the click outright.

    /// A prompt with `cmd` typed at it and the cursor left at the end.
    fn terminal_at_prompt(cols: usize, rows: usize, cmd: &str) -> super::TerminalState {
        let mut terminal = super::TerminalState::new(cols, rows);
        terminal.process_input(b"\x1b]133;A\x1b\\$ \x1b]133;B\x1b\\");
        terminal.process_input(cmd.as_bytes());
        terminal
    }

    #[test]
    fn a_click_left_of_the_cursor_walks_back_to_it() {
        let terminal = terminal_at_prompt(32, 4, "echo hello");
        assert_eq!(
            (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col),
            (0, 12)
        );
        assert_eq!(
            terminal.click_cursor_move(0, 7, true),
            b"\x1b[D".repeat(5),
            "five characters back from the end of `hello`"
        );
    }

    #[test]
    fn a_click_past_the_command_stops_at_its_end() {
        // The dangerous direction: in jsh a `Right` at end-of-buffer accepts
        // the inline suggestion, so clicking the empty space after a command
        // must not spend a single extra arrow.
        let mut terminal = terminal_at_prompt(32, 4, "echo hi");
        assert!(terminal.click_cursor_move(0, 30, true).is_empty());

        terminal.process_input(b"\x1b[D\x1b[D\x1b[D");
        assert_eq!(
            (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col),
            (0, 6)
        );
        assert_eq!(terminal.click_cursor_move(0, 30, true), b"\x1b[C".repeat(3));
    }

    /// A prompt with `typed` at it and `ghost` painted past the cursor the way
    /// a fish-style shell previews a completion.
    ///
    /// The byte shape is jsh's own, captured from the running shell: the
    /// suggestion in ANSI colour 8, then the cursor parked back at the end of
    /// the typed text with CHA.
    fn terminal_with_suggestion(
        cols: usize,
        rows: usize,
        typed: &str,
        ghost: &str,
    ) -> super::TerminalState {
        let mut terminal = terminal_at_prompt(cols, rows, typed);
        let col = terminal.vt.screen.cursor_col;
        terminal.process_input(format!("\x1b[38;5;8m{ghost}\x1b[0m\x1b[{}G", col + 1).as_bytes());
        terminal
    }

    #[test]
    fn an_inline_suggestion_is_not_part_of_the_input() {
        // The whole reason the span has to end where the *buffer* ends: those
        // grey cells are a preview, and every `Right` spent on them is jsh
        // accepting a command the user never typed.
        let terminal = terminal_with_suggestion(32, 4, "echo he", "llo world");
        assert_eq!(
            (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col),
            (0, 9)
        );

        assert!(
            terminal.click_cursor_move(0, 30, true).is_empty(),
            "clicking the empty space past the suggestion must not accept it"
        );
        assert!(
            terminal.click_cursor_move(0, 12, true).is_empty(),
            "nor may clicking the suggestion itself, which is not a place to edit"
        );
        assert_eq!(
            terminal.click_cursor_move(0, 5, true),
            b"\x1b[D".repeat(4),
            "moving back into what was really typed still works"
        );
    }

    /// A prompt with `typed` at it, a right-aligned decoration painted flush
    /// with the terminal's right edge (the way jsh and fish show the previous
    /// command's duration), and the cursor back at the end of the typed text.
    fn terminal_with_rprompt(
        cols: usize,
        rows: usize,
        typed: &str,
        rprompt: &str,
    ) -> super::TerminalState {
        let mut terminal = terminal_at_prompt(cols, rows, typed);
        let col = terminal.vt.screen.cursor_col;
        terminal.process_input(
            format!(
                "\x1b[{}G\x1b[33m{rprompt}\x1b[0m\x1b[{}G",
                cols - rprompt.chars().count() + 1,
                col + 1
            )
            .as_bytes(),
        );
        terminal
    }

    #[test]
    fn a_right_aligned_duration_is_not_part_of_the_input() {
        // jsh keeps its last suggestion even while the cursor sits mid-buffer
        // — it just stops drawing it. Arrows sent past the buffer end would
        // accept that invisible text, so the span must stop at the typed
        // command, not at the duration display parked against the right edge.
        let mut terminal = terminal_with_rprompt(32, 4, "echo hello", "2.3s");
        terminal.process_input(b"\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D");
        assert_eq!(
            (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col),
            (0, 7)
        );

        assert_eq!(
            terminal.click_cursor_move(0, 30, true),
            b"\x1b[C".repeat(5),
            "a click on the duration walks to the end of the command and stops"
        );
        assert_eq!(
            terminal.click_cursor_move(0, 20, true),
            b"\x1b[C".repeat(5),
            "so does a click in the gap before it"
        );
    }

    #[test]
    fn an_interior_gap_away_from_the_edge_stays_reachable() {
        // The decoration rule must not eat genuine input: a wide run of
        // spaces inside a command whose tail stops short of the right edge is
        // buffer.
        let mut terminal = terminal_at_prompt(40, 4, "echo 'a          b'");
        terminal.process_input(b"\x1b[D".repeat(15).as_slice());
        assert_eq!(
            (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col),
            (0, 6)
        );
        assert_eq!(
            terminal.click_cursor_move(0, 38, true),
            b"\x1b[C".repeat(15),
            "clicking past the command still reaches its real end"
        );
    }

    #[test]
    fn ordinary_text_past_the_cursor_is_still_reachable() {
        // The mirror image: text right of the cursor that is *not* suggestion-
        // styled belongs to the buffer, so a click must still travel to it.
        let mut terminal = terminal_at_prompt(32, 4, "echo hello");
        terminal.process_input(b"\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D");
        assert_eq!(
            (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col),
            (0, 7)
        );
        assert_eq!(terminal.click_cursor_move(0, 30, true), b"\x1b[C".repeat(5));
    }

    #[test]
    fn a_click_on_the_prompt_goes_to_the_start_of_the_line() {
        let terminal = terminal_at_prompt(32, 4, "ls");
        assert_eq!(terminal.click_cursor_move(0, 0, true), b"\x1b[D".repeat(4));
    }

    #[test]
    fn a_click_in_a_completed_block_preserves_the_live_cursor() {
        let mut terminal = super::TerminalState::new(32, 4);
        terminal.process_input(b"completed output\r\n");
        terminal.process_input(b"\x1b]133;A\x1b\\$ \x1b]133;B\x1b\\echo hello");
        assert_eq!(
            (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col),
            (1, 12)
        );
        assert!(
            terminal.click_cursor_move(0, 7, true).is_empty(),
            "history interaction must not synthesize Left/Home for the live editor"
        );
        assert_eq!(
            terminal.click_cursor_move(1, 7, true),
            b"\x1b[D".repeat(5),
            "click-to-place remains active on the current input row"
        );
    }

    #[test]
    fn a_click_follows_a_soft_wrap_onto_the_previous_row() {
        // 10 columns: "$ " plus 12 characters wraps onto a second row.
        let terminal = terminal_at_prompt(10, 4, "abcdefghijkl");
        assert_eq!(
            (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col),
            (1, 4)
        );
        assert_eq!(terminal.click_cursor_move(0, 4, true), b"\x1b[D".repeat(10));
    }

    #[test]
    fn wide_characters_cost_one_arrow_each() {
        let terminal = terminal_at_prompt(32, 4, "echo 你好世界");
        assert_eq!(
            (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col),
            (0, 15)
        );
        assert_eq!(
            terminal.click_cursor_move(0, 7, true),
            b"\x1b[D".repeat(4),
            "four characters, not the eight cells they cover"
        );
    }

    #[test]
    fn a_disabled_config_sends_nothing() {
        let terminal = terminal_at_prompt(32, 4, "echo hello");
        assert!(terminal.click_cursor_move(0, 7, false).is_empty());
    }

    #[test]
    fn a_running_command_keeps_the_click() {
        let mut terminal = terminal_at_prompt(32, 4, "less big.log");
        terminal.process_input(b"\x1b]133;C\x1b\\");
        assert!(terminal.click_cursor_move(0, 7, true).is_empty());
    }

    #[test]
    fn mouse_reporting_and_the_alternate_screen_keep_the_click() {
        let mut terminal = terminal_at_prompt(32, 4, "echo hello");
        terminal.process_input(b"\x1b[?1000h");
        assert!(terminal.click_cursor_move(0, 7, true).is_empty());
        terminal.process_input(b"\x1b[?1000l");
        assert!(!terminal.click_cursor_move(0, 7, true).is_empty());

        terminal.process_input(b"\x1b[?1049h");
        assert!(terminal.click_cursor_move(0, 7, true).is_empty());
    }

    #[test]
    fn scrolled_back_clicks_are_history_not_input() {
        let mut terminal = terminal_at_prompt(20, 3, "echo hello");
        terminal.process_input(b"\r\nfiller\r\nfiller\r\nfiller\r\n");
        terminal.scroll_offset = 1;
        assert!(
            terminal.click_cursor_move(0, 3, true).is_empty(),
            "viewport rows no longer line up with grid rows"
        );
    }

    #[test]
    fn application_cursor_keys_switch_the_arrow_encoding() {
        let mut terminal = terminal_at_prompt(32, 4, "echo hello");
        terminal.process_input(b"\x1b[?1h");
        assert_eq!(terminal.click_cursor_move(0, 11, true), b"\x1bOD".to_vec());
    }

    /// Every wide lead must own the continuation beside it, and every
    /// continuation must follow a lead: the renderer relies on both.
    fn assert_wide_pairs_intact(terminal: &TerminalState, row: usize) {
        let cols = terminal.vt.screen.grid.row_len();
        for col in 0..cols {
            let cell = terminal.vt.screen.grid.get(row, col);
            if cell.flags.wide() {
                assert!(
                    col + 1 < cols
                        && terminal
                            .vt
                            .screen
                            .grid
                            .get(row, col + 1)
                            .flags
                            .wide_continuation(),
                    "lead at {col} lost its continuation"
                );
            }
            if cell.flags.wide_continuation() {
                assert!(
                    col > 0 && terminal.vt.screen.grid.get(row, col - 1).flags.wide(),
                    "continuation at {col} lost its lead"
                );
            }
        }
    }

    /// A wide character whose continuation lands on another wide character's
    /// lead used to leave that neighbour's continuation behind; the next
    /// character written there then "repaired" the stale pair by blanking the
    /// new character's own continuation.
    #[test]
    fn wide_char_over_a_shifted_wide_pair_keeps_its_continuation() {
        let mut terminal = TerminalState::new(10, 2);
        terminal.process_input("中文\r 中文".as_bytes());

        let lead = terminal.vt.screen.grid.get(0, 1);
        assert_eq!(lead.character, '中');
        assert!(lead.flags.wide());
        assert!(terminal.vt.screen.grid.get(0, 2).flags.wide_continuation());
        assert_eq!(terminal.vt.screen.grid.get(0, 3).character, '文');
        assert_wide_pairs_intact(&terminal, 0);
    }

    /// IRM shifts the row one cell per character; a pair cut by the shift
    /// has to go as a whole, like ICH.
    #[test]
    fn insert_mode_does_not_split_a_double_width_pair() {
        let mut terminal = TerminalState::new(10, 2);
        terminal.process_input("ab中cd".as_bytes());

        // Insert with the cursor on the continuation half of 中.
        terminal.process_input(b"\x1b[1;4H\x1b[4hX");

        assert_eq!(terminal.vt.screen.grid.get(0, 3).character, 'X');
        assert_wide_pairs_intact(&terminal, 0);
    }

    #[test]
    fn vertical_tab_and_form_feed_act_as_line_feed() {
        let mut terminal = TerminalState::new(10, 4);
        terminal.process_input(b"a\x0bb\x0cc\x00");

        assert_eq!(terminal.vt.screen.grid.get(0, 0).character, 'a');
        assert_eq!(terminal.vt.screen.grid.get(1, 1).character, 'b');
        assert_eq!(terminal.vt.screen.grid.get(2, 2).character, 'c');
        assert_eq!(terminal.get_cursor_pos(), (2, 3));
    }

    /// `ESC <intermediates> <final>` is one sequence however many bytes it
    /// takes; stopping after two printed the final as text.
    #[test]
    fn three_byte_escapes_are_consumed_whole() {
        let mut terminal = TerminalState::new(20, 2);
        terminal.process_input(b"a\x1b%Gb\x1b*Bc\x1b#3d\x1b(%5e\x1b");
        terminal.process_input(b" ");
        terminal.process_input(b"Ff");

        let row: String = (0..6)
            .map(|c| terminal.vt.screen.grid.get(0, c).character)
            .collect();
        assert_eq!(row, "abcdef");

        // Designations frost implements still switch the character set.
        terminal.process_input(b"\x1b(0q\x1b(Bq");
        assert_eq!(terminal.vt.screen.grid.get(0, 6).character, '─');
        assert_eq!(terminal.vt.screen.grid.get(0, 7).character, 'q');
    }

    #[test]
    fn decxcpr_keeps_the_private_marker() {
        let mut terminal = TerminalState::new(20, 5);
        terminal.process_input(b"\x1b[3;7H\x1b[?6n\x1b[6n");

        assert_eq!(
            String::from_utf8(terminal.get_output()).unwrap(),
            "\x1b[?3;7R\x1b[3;7R"
        );
    }

    #[test]
    fn frost_cursor_reports_stay_absolute_while_origin_and_wrap_are_pending() {
        let mut terminal = TerminalState::new(12, 6);
        terminal.vt.screen.scroll_region_top = 2;
        terminal.vt.screen.scroll_region_bottom = 4;
        terminal.vt.screen.origin_mode = true;
        terminal.vt.screen.cursor_row = 3;
        terminal.vt.screen.cursor_col = 11;
        terminal.vt.screen.pending_wrap = true;
        terminal.process_input(b"\x1b[5n\x1b[?6n\x1b[6n");
        assert_eq!(terminal.get_output(), b"\x1b[0n\x1b[?4;12R\x1b[4;12R");
        assert_eq!(
            (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col),
            (3, 11)
        );
        assert!(terminal.vt.screen.pending_wrap);
    }

    #[test]
    fn fragmented_frost_cursor_reports_preserve_query_order_and_admission() {
        let mut terminal = TerminalState::new(12, 6);
        terminal.vt.screen.scroll_region_top = 2;
        terminal.vt.screen.scroll_region_bottom = 4;
        terminal.vt.screen.origin_mode = true;
        terminal.vt.screen.cursor_row = 3;
        terminal.vt.screen.cursor_col = 11;
        terminal.vt.screen.pending_wrap = true;

        terminal.process_input(b"\x1b[?");
        assert!(terminal.get_output().is_empty());
        terminal.process_input(b"6n\x1b[?5n\x1b[>6n\x1b[?6$n\x1b[");
        assert_eq!(terminal.get_output(), b"\x1b[?4;12R");
        terminal.process_input(b"5n\x1b[6");
        assert_eq!(terminal.get_output(), b"\x1b[0n");
        terminal.process_input(b"n\x1b[7c\x1b[>123");
        assert_eq!(terminal.get_output(), b"\x1b[4;12R\x1b[?65;1;9c");
        terminal.process_input(b"c\x1b[?c\x1b[=c\x1b[$c\x1b[>$c\x1b[?6n");
        assert_eq!(
            terminal.get_output(),
            b"\x1b[>1;7802;0c\x1bP!|00000000\x1b\\\x1b[?4;12R"
        );
        assert_eq!(
            (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col),
            (3, 11)
        );
        assert!(terminal.vt.screen.pending_wrap);
    }

    /// Kimi Code picks its palette from `CSI ? 996 n`.
    /// Mode 2031 subscribers get the DSR 996 report unprompted on a
    /// dark/light flip of the theme background, and only then.
    #[test]
    fn mode_2031_reports_a_theme_flip_unprompted() {
        let mut terminal = TerminalState::new(20, 4);
        terminal.process_input(b"\x1b[?2031h");
        let _ = terminal.get_output();
        terminal.set_default_colors((0xdd, 0xdd, 0xdd), (0x10, 0x10, 0x10), (0xff, 0xff, 0xff));
        assert!(terminal.get_output().is_empty());
        terminal.set_default_colors((0x20, 0x20, 0x20), (0xf5, 0xf5, 0xf0), (0, 0, 0));
        assert_eq!(terminal.get_output(), b"\x1b[?997;2n");
        terminal.set_default_colors((0x20, 0x20, 0x20), (0xf5, 0xf5, 0xf0), (0, 0, 0));
        assert!(terminal.get_output().is_empty());
        terminal.process_input(b"\x1b[?2031l");
        terminal.set_default_colors((0xdd, 0xdd, 0xdd), (0x10, 0x10, 0x10), (0xff, 0xff, 0xff));
        assert!(terminal.get_output().is_empty());
    }

    #[test]
    fn colour_scheme_query_follows_the_default_background() {
        let mut terminal = TerminalState::new(20, 5);
        terminal.process_input(b"\x1b[?996n");
        assert_eq!(terminal.get_output(), b"\x1b[?997;1n");

        terminal.set_default_colors((0x20, 0x20, 0x20), (0xfd, 0xf6, 0xe3), (0, 0, 0));
        terminal.process_input(b"\x1b[?996n");
        assert_eq!(terminal.get_output(), b"\x1b[?997;2n");

        // An app's own OSC 11 background is what is painted, so it decides.
        terminal.process_input(b"\x1b]11;#101010\x07\x1b[?996n");
        assert_eq!(terminal.get_output(), b"\x1b[?997;1n");
    }

    /// Colour queries report the theme, an explicit set still wins, and the
    /// reply ends with the terminator the query used.
    #[test]
    fn osc_colour_queries_report_theme_colours_with_the_query_terminator() {
        let mut terminal = TerminalState::new(20, 5);
        terminal.set_default_colors((0x11, 0x22, 0x33), (0xfd, 0xf6, 0xe3), (0xaa, 0xbb, 0xcc));
        let mut ansi = [(0, 0, 0); 16];
        ansi[1] = (0xdc, 0x32, 0x2f);
        terminal.set_ansi_colors(ansi);

        terminal.process_input(b"\x1b]10;?\x07\x1b]11;?\x1b\\\x1b]12;?\x07\x1b]4;1;?\x07");
        assert_eq!(
            String::from_utf8(terminal.get_output()).unwrap(),
            "\x1b]10;rgb:1111/2222/3333\x07\
             \x1b]11;rgb:fdfd/f6f6/e3e3\x1b\\\
             \x1b]12;rgb:aaaa/bbbb/cccc\x07\
             \x1b]4;1;rgb:dcdc/3232/2f2f\x07"
        );

        // Fragmented across reads, the BEL still reaches the reply.
        terminal.process_input(b"\x1b]10;#");
        terminal.process_input(b"010203\x07\x1b]10");
        terminal.process_input(b";?\x07");
        assert_eq!(
            String::from_utf8(terminal.get_output()).unwrap(),
            "\x1b]10;rgb:0101/0202/0303\x07"
        );
    }

    #[test]
    fn xtwinops_16_reports_cell_size_in_pixels() {
        let mut terminal = TerminalState::new(80, 24);
        terminal.set_viewport_pixel_size(80 * 9, 24 * 18);
        terminal.process_input(b"\x1b[16t");

        assert_eq!(terminal.get_output(), b"\x1b[6;18;9t");
    }

    #[test]
    fn decrqm_reports_implemented_modes_truthfully() {
        let mut terminal = TerminalState::new(20, 5);
        terminal.process_input(b"\x1b[?1004h\x1b[?2031h\x1b[?25l\x1b[4h");
        terminal.process_input(
            b"\x1b[?1004$p\x1b[?2031$p\x1b[?25$p\x1b[?7$p\x1b[?2004$p\x1b[?1016$p\x1b[4$p\x1b[20$p",
        );

        assert_eq!(
            String::from_utf8(terminal.get_output()).unwrap(),
            "\x1b[?1004;1$y\x1b[?2031;1$y\x1b[?25;2$y\x1b[?7;1$y\x1b[?2004;2$y\
             \x1b[?1016;0$y\x1b[4;1$y\x1b[20;4$y"
        );
    }

    /// Shrinking a mostly empty pane drops the blank rows under the prompt
    /// instead of pushing the rows above it into history.
    #[test]
    fn shrinking_rows_drops_blank_rows_below_the_cursor_first() {
        let mut terminal = TerminalState::new(60, 20);
        terminal.process_input(b"\x1b[H\x1b[J\r\nline two\r\nline three\r\n$ ");
        terminal.on_resize(60, 12);

        let row = |t: &TerminalState, r: usize| -> String {
            let text: String = (0..t.vt.screen.grid.row_len())
                .map(|c| t.vt.screen.grid.get(r, c).character)
                .collect();
            text.trim_end().to_string()
        };
        assert_eq!(row(&terminal, 1), "line two");
        assert_eq!(row(&terminal, 2), "line three");
        assert_eq!(terminal.get_cursor_pos(), (3, 2));
        assert_eq!(terminal.scrollback_len(), 0);

        // A full screen still pushes its top rows into history and keeps the
        // cursor row visible.
        let mut full = TerminalState::new(60, 20);
        for n in 0..19 {
            full.process_input(format!("row {n}\r\n").as_bytes());
        }
        full.process_input(b"$ ");
        full.on_resize(60, 12);
        assert_eq!(full.scrollback_len(), 8);
        assert_eq!(full.get_cursor_pos(), (11, 2));
        assert_eq!(row(&full, 11), "$");
        assert_eq!(row(&full, 0), "row 8");
    }
    #[test]
    fn cancelled_control_strings_resume_visible_text_at_every_split() {
        for prefix in [
            b"\x1b]0;unfinished".as_slice(),
            b"\x1b_Gi=1",
            b"\x1bP$qm",
            b"\x1b^ignored",
            b"\x1bXignored",
        ] {
            for cancel in [0x18, 0x1a] {
                let mut bytes = prefix.to_vec();
                bytes.push(cancel);
                bytes.extend_from_slice(b"ok");
                for split in 0..=bytes.len() {
                    let mut terminal = TerminalState::new(16, 2);
                    terminal.process_input(&bytes[..split]);
                    terminal.process_input(&bytes[split..]);
                    assert_eq!(
                        terminal.vt.screen.grid[0][0].character, 'o',
                        "prefix={prefix:?}, cancel={cancel}, split={split}"
                    );
                    assert_eq!(terminal.vt.screen.grid[0][1].character, 'k');
                    assert!(terminal.titles.window_title.is_empty());
                }
            }
        }
    }

    #[test]
    fn a_real_reset_interrupts_control_strings_at_every_split() {
        for prefix in [
            b"\x1b]0;unfinished".as_slice(),
            b"\x1b_Gi=1",
            b"\x1bP$qm",
            b"\x1b^ignored",
            b"\x1bXignored",
            b"\x1b",
        ] {
            let mut bytes = prefix.to_vec();
            bytes.extend_from_slice(b"\x1bcok");
            for split in 0..=bytes.len() {
                let mut terminal = TerminalState::new(16, 2);
                terminal.process_input(b"old\x1b[?2004h");
                terminal.process_input(&bytes[..split]);
                terminal.process_input(&bytes[split..]);
                assert_eq!(
                    terminal.vt.screen.grid[0][0].character, 'o',
                    "prefix={prefix:?}, split={split}"
                );
                assert_eq!(
                    terminal.vt.screen.grid[0][1].character, 'k',
                    "prefix={prefix:?}, split={split}"
                );
                assert!(!terminal.vt.protocol.modes().contains(&2004));
                assert!(terminal.titles.window_title.is_empty());
            }
        }
    }

    #[test]
    fn discarded_oversized_apc_cancels_but_does_not_execute_embedded_reset() {
        for suffix in [b"\x18ok".as_slice(), b"\x1aok", b"\x1bcSECRET\x1b\\ok"] {
            let mut terminal = TerminalState::new(16, 2);
            let mut oversized = b"\x1b_Gi=1;".to_vec();
            oversized.resize(MAX_PENDING_ESCAPE + 3, b'A');
            terminal.process_input(&oversized);
            assert_eq!(
                terminal.vt.parser.pending_kind(),
                super::PendingKind::String(super::StringKind::Apc)
            );
            for byte in suffix {
                terminal.process_input(&[*byte]);
            }
            assert_eq!(terminal.vt.parser.pending_kind(), super::PendingKind::None);
            assert_eq!(terminal.vt.screen.grid[0][0].character, 'o');
            assert_eq!(terminal.vt.screen.grid[0][1].character, 'k');
        }
    }

    #[test]
    fn undo_clear_graphics_reapplies_the_placement_budget_after_new_output() {
        let mut terminal = TerminalState::new(30, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07old\r\n\x1b]133;C\x07\x1b_Gf=32,s=1,v=1,a=t,i=51,q=2;AQIDBA==\x1b\\");
        for placement in 1..=1024 {
            terminal.process_input(format!("\x1b_Ga=p,i=51,p={placement},q=2\x1b\\").as_bytes());
        }
        terminal.process_input(
            b"\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07new\r\n\x1b]133;C\x07",
        );
        assert_eq!(terminal.kitty_graphics.get_placements().len(), 1024);
        assert_eq!(terminal.clear_completed_blocks(), 1);
        terminal.process_input(b"\x1b_Gf=32,s=1,v=1,a=t,i=52,q=2;BQYHCA==\x1b\\");
        for placement in 1..=1024 {
            terminal.process_input(format!("\x1b_Ga=p,i=52,p={placement},q=2\x1b\\").as_bytes());
        }
        assert_eq!(terminal.undo_clear_completed_blocks(), 1);
        assert_eq!(terminal.kitty_graphics.get_placements().len(), 1024);
        assert!(terminal
            .kitty_graphics
            .get_placements()
            .iter()
            .all(|placement| placement.image_id == 52));
    }

    #[test]
    fn raw_selection_tracks_prefix_eviction_and_limit_shrink() {
        for shrink in [false, true] {
            let mut terminal = TerminalState::new(8, 2);
            terminal.set_max_scrollback(2);
            terminal.process_input(b"one\r\ntwo\r\nthree\r\nfour");
            terminal.select_word_at(0, 1);
            assert_eq!(terminal.copy_selection().as_deref(), Some("three"));
            if shrink {
                terminal.set_max_scrollback(1);
            } else {
                terminal.process_input(b"\r\nfive");
            }
            assert_eq!(terminal.copy_selection().as_deref(), Some("three"));
        }
    }

    #[test]
    fn raw_history_selection_is_rebased_or_cleared_when_its_endpoint_is_evicted() {
        for (viewport_row, expected) in [(0, None), (1, Some("two"))] {
            let mut terminal = TerminalState::new(8, 2);
            terminal.set_max_scrollback(2);
            terminal.process_input(b"one\r\ntwo\r\nthree\r\nfour");
            terminal.scroll(2);
            terminal.select_word_at(viewport_row, 1);
            terminal.process_input(b"\r\nfive");
            assert_eq!(terminal.copy_selection().as_deref(), expected);
        }
    }

    #[test]
    fn raw_selection_keeps_reverse_rectangle_coordinates_during_prefix_trim() {
        let mut terminal = TerminalState::new(8, 2);
        terminal.set_max_scrollback(2);
        terminal.process_input(b"one\r\ntwo\r\nthree\r\nfour");
        terminal.start_selection_with_mode((1, 2), super::SelectionMode::Block);
        terminal.update_selection((0, 0));
        let before = terminal.copy_selection();
        assert_eq!(before.as_deref(), Some("thr\nfou"));
        terminal.process_input(b"\r\nfive");
        assert_eq!(terminal.copy_selection(), before);
    }

    #[test]
    fn raw_snapshot_copy_rebases_history_and_keeps_the_live_grid_selected() {
        for history in [false, true] {
            let mut terminal = TerminalState::new(8, 2);
            terminal.set_max_scrollback(3);
            terminal.process_input(b"one\r\ntwo\r\nthree\r\nfour");
            if history {
                terminal.scroll(2);
                terminal.select_word_at(1, 1);
                assert_eq!(terminal.copy_selection().as_deref(), Some("two"));
            } else {
                terminal.select_word_at(0, 1);
                assert_eq!(terminal.copy_selection().as_deref(), Some("three"));
            }
            let before = terminal.copy_selection();
            terminal.archive_visible_screen_to_scrollback_with_options(false, false);
            assert_eq!(terminal.copy_selection(), before);
        }
    }

    #[test]
    fn raw_snapshot_copy_clears_an_evicted_history_endpoint() {
        let mut terminal = TerminalState::new(8, 2);
        terminal.set_max_scrollback(2);
        terminal.process_input(b"one\r\ntwo\r\nthree\r\nfour");
        terminal.scroll(2);
        terminal.select_word_at(1, 1);
        assert_eq!(terminal.copy_selection().as_deref(), Some("two"));
        terminal.archive_visible_screen_to_scrollback_with_options(false, false);
        assert_eq!(terminal.copy_selection(), None);
    }

    #[test]
    fn raw_selection_after_clear_tracks_rows_prepended_by_undo() {
        for cap in [2, 100] {
            let mut terminal = TerminalState::new(16, 4);
            terminal.set_max_scrollback(cap);
            emit_zone(&mut terminal, 0);
            assert_eq!(terminal.clear_completed_blocks(), 1);
            terminal.process_input(b"newword");
            terminal.select_word_at(terminal.vt.screen.cursor_row, 1);
            assert_eq!(terminal.copy_selection().as_deref(), Some("newword"));
            assert_eq!(terminal.undo_clear_completed_blocks(), 1);
            assert_eq!(terminal.copy_selection().as_deref(), Some("newword"));
        }
    }

    #[test]
    fn retiring_a_snapshot_clears_endpoints_in_its_removed_history_tail() {
        let mut terminal = TerminalState::new(12, 3);
        terminal.process_input(b"\x1b[?1049h\x1b[?2026hfirst\r\nsecond\x1b[?2026l");
        assert!(terminal.provisional_alt_snapshot.is_some());
        terminal.select_text((0, 0), (0, 4));
        assert_eq!(terminal.copy_selection().as_deref(), Some("first"));
        terminal.retire_provisional_alt_snapshot();
        assert_eq!(terminal.copy_selection(), None);
    }

    #[test]
    fn raw_selection_retention_matrix_covers_small_caps_and_both_directions() {
        for cap in [0, 1, 2] {
            for reverse in [false, true] {
                for rectangular in [false, true] {
                    for change in ["scroll", "copy", "shrink"] {
                        let mut terminal = TerminalState::new(8, 3);
                        terminal.set_max_scrollback(cap);
                        terminal.process_input(b"aaa\r\nbbb\r\nccc\r\nddd\r\neee\r\nfff");
                        let (anchor, active) = if reverse {
                            ((1, 2), (0, 0))
                        } else {
                            ((0, 0), (1, 2))
                        };
                        let mode = if rectangular {
                            super::SelectionMode::Block
                        } else {
                            super::SelectionMode::Normal
                        };
                        terminal.start_selection_with_mode(anchor, mode);
                        terminal.update_selection(active);
                        let before = terminal.copy_selection();
                        assert!(before
                            .as_ref()
                            .is_some_and(|text| text.contains("ddd") && text.contains("eee")));
                        match change {
                            "scroll" => terminal.process_input(b"\r\nggg"),
                            "copy" => {
                                terminal.archive_visible_screen_to_scrollback_with_options(
                                    false, false,
                                );
                            }
                            "shrink" => terminal.set_max_scrollback(0),
                            _ => unreachable!(),
                        }
                        assert_eq!(
                            terminal.copy_selection(),
                            before,
                            "cap={cap} reverse={reverse} rectangular={rectangular} change={change}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn raw_snapshot_copy_refuses_alt_buffer_without_rebasing_selection() {
        let mut terminal = TerminalState::new(8, 3);
        terminal.set_max_scrollback(0);
        terminal.process_input(b"\x1b[?1049haaa\r\nbbb");
        terminal.start_selection_with_mode((0, 0), super::SelectionMode::Normal);
        terminal.update_selection((1, 2));
        let before = terminal.copy_selection();
        let selection = terminal.selection;
        let history = terminal.scrollback_len();
        terminal.archive_visible_screen_to_scrollback_with_options(false, false);
        assert_eq!(terminal.scrollback_len(), history);
        assert_eq!(terminal.selection, selection);
        assert_eq!(terminal.copy_selection(), before);
    }
}

#[cfg(test)]
mod shared_watch_native_tests {
    use super::*;
    use crate::organism_watch::{CommandIdentity, WatchObservation};
    use jterm_core::organism::WatchRhythm;
    use std::time::Duration;

    const START: &[u8] = b"\x1b]133;A\x07\x1b]133;B\x07echo x\x1b]133;C\x07";
    const END: &[u8] = b"\x1b]133;D;0\x07";
    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }
    fn feed(
        terminal: &mut TerminalState,
        watch: &mut WatchObservation,
        bytes: &[u8],
        seq: u64,
        read: u64,
        dispatch: u64,
    ) {
        terminal.process_batch(bytes);
        let command = terminal.watch_generation().map(|command| CommandIdentity {
            owner: 1,
            fd: 7,
            source: 11,
            command,
        });
        watch.batch(
            command,
            terminal.watch_batch(),
            seq,
            (ms(read), ms(dispatch)),
            true,
            !bytes.is_empty(),
        );
        watch.sync(Some((1, 7, 11)), terminal.watch_generation(), ms(dispatch));
    }
    #[test]
    fn native_watch_only_accepted_c_mints_generation() {
        let mut t = TerminalState::new(40, 8);
        t.process_batch(b"\x1b]133;C\x07");
        assert_eq!(t.watch_generation(), None);
        assert_eq!(t.watch_batch().starts, 0);
        t.process_batch(START);
        assert_eq!(t.watch_generation(), Some(1));
        assert_eq!(t.watch_batch().starts, 1);
        t.process_batch(b"\x1b]133;C\x07");
        assert_eq!(t.watch_generation(), Some(1));
        assert_eq!(t.watch_batch().starts, 0);
        t.process_batch(END);
        assert_eq!(t.watch_generation(), None);
        assert!(t.watch_batch().ended);
    }
    #[test]
    fn native_watch_fragmented_marker_is_bounded_and_not_trusted_start() {
        let mut t = TerminalState::new(40, 8);
        t.process_batch(b"\x1b]133;A\x07\x1b]133;B\x07echo x\x1b]13");
        t.process_batch(b"3;C\x07");
        assert_eq!(t.watch_generation(), Some(1));
        assert_eq!(t.watch_batch().starts, 1);
        assert!(t.watch_batch().fragmented);
        t.process_batch(b"x");
        assert_eq!(t.watch_batch(), WatchBatch::default());
        assert!(std::mem::size_of::<WatchBatch>() <= 8);
    }
    #[test]
    fn native_watch_coalesced_mixed_commands_cannot_borrow_previous_output() {
        let mut t = TerminalState::new(40, 8);
        let mut w = WatchObservation::default();
        w.sync(Some((1, 7, 11)), None, ms(0));
        let bytes = [START, b"first", END, START, b"second", END, START, b"third"].concat();
        feed(&mut t, &mut w, &bytes, 1, 10, 20);
        assert_eq!(t.watch_generation(), Some(3));
        assert_eq!(t.watch_batch().starts, 2); // bounded 0/1/many
        assert!(t.watch_batch().ended);
        assert_eq!(t.take_completed_commands().len(), 2);
        for (seq, read) in [(2, 100), (3, 200), (4, 300)] {
            feed(&mut t, &mut w, b"out", seq, read, read + 10);
        }
        assert_eq!(w.rhythm(1, ms(300)), WatchRhythm::Steady);
        feed(&mut t, &mut w, b"out", 5, 400, 410);
        assert_eq!(w.rhythm(1, ms(400)), WatchRhythm::Busy);
    }
    #[test]
    fn native_watch_control_only_nonempty_batches_keep_existing_activity_definition() {
        let mut t = TerminalState::new(40, 8);
        let mut w = WatchObservation::default();
        w.sync(Some((1, 7, 11)), None, ms(0));
        feed(&mut t, &mut w, START, 0, 10, 20);
        for (seq, read) in [(1, 100), (2, 200), (3, 300)] {
            feed(&mut t, &mut w, b"\x1b[2K\r", seq, read, read + 10);
        }
        assert_eq!(w.rhythm(1, ms(300)), WatchRhythm::Busy);
        assert_eq!(t.watch_batch(), WatchBatch::default());
    }
    #[test]
    fn native_watch_prompt_reset_and_alt_are_summary_boundaries_only() {
        for boundary in [
            b"\x1b]133;A\x07".as_slice(),
            b"\x1bc".as_slice(),
            b"\x1b[?1049h\x1b[?1049l".as_slice(),
        ] {
            let mut t = TerminalState::new(40, 8);
            t.process_batch(START);
            t.process_batch(boundary);
            assert!(t.watch_batch().boundary);
            if boundary == b"\x1b]133;A\x07" {
                assert!(t.watch_batch().ended);
            } else {
                assert!(t.watch_batch().interrupted);
            }
        }
    }
    #[test]
    fn native_watch_generation_exhaustion_does_not_stop_terminal_execution() {
        let mut t = TerminalState::new(40, 8);
        t.watch_generation = Some(u64::MAX);
        t.process_batch(START);
        assert!(t.is_command_running());
        assert_eq!(t.watch_generation(), None);
        t.process_batch(END);
        assert!(!t.is_command_running());
        assert_eq!(t.take_completed_commands().len(), 1);
        t.process_batch(START);
        assert_eq!(t.watch_generation(), None);
        assert!(t.is_command_running());
    }
    #[test]
    fn native_watch_settled_age_stays_native_after_observation_restore() {
        let mut t = TerminalState::new(40, 8);
        t.process_batch(START);
        t.current_command_started_at = Some(std::time::Instant::now() - Duration::from_secs(61));
        let mut w = WatchObservation::default();
        w.sync(Some((1, 7, 11)), t.watch_generation(), ms(5000));
        assert!(t.running_duration_ms().unwrap() >= 60_000);
        assert_eq!(w.rhythm(1, ms(5000)), WatchRhythm::Steady);
    }
}

#[cfg(test)]
mod block_spacing_tests {
    use super::*;

    fn fixture(cols: usize, rows: usize) -> TerminalState {
        let mut terminal = TerminalState::new(cols, rows);
        terminal.process_input(
            concat!(
                "\x1b]133;A\x07$ \x1b]133;B\x07one\r\n\x1b]133;C\x07",
                "\x1b]8;;https://example.com\x07LEFT中\x1b]8;;\x07\r\n\x1b]133;D;0\x07",
                "\x1b]133;A\x07$ \x1b]133;B\x07two\r\n\x1b]133;C\x07RIGHT\r\n\x1b]133;D;1\x07",
                "\x1b]133;A\x07$ \x1b]133;B\x07"
            )
            .as_bytes(),
        );
        terminal
    }

    #[test]
    fn collapsed_preview_uses_finalized_zone_identity_and_retires_with_capture() {
        let mut terminal = fixture(80, 16);
        assert_eq!(terminal.command_zones[0].output_preview, "LEFT中");
        assert_eq!(terminal.command_zones[1].output_preview, "RIGHT");
        let first = terminal.command_zones[0].id;
        let mut policy = ProjectionPolicy::new();
        assert!(policy.collapse(first));
        let view = terminal.get_projected_viewport_with_policy(true, &policy, usize::MAX);
        let key = view
            .row_kinds()
            .iter()
            .find_map(|kind| match kind {
                ProjectedRowKind::CollapsedSummary { key, .. } => Some(*key),
                _ => None,
            })
            .expect("real collapsed summary");
        assert_eq!(key.zone_id, first);
        assert_eq!(
            terminal.zone_by_id(key.zone_id).unwrap().output_preview,
            "LEFT中"
        );
        terminal.enforce_captured_output_budget(0);
        assert!(terminal
            .zone_by_id(first)
            .unwrap()
            .captured_output
            .is_none());
        assert!(terminal
            .zone_by_id(first)
            .unwrap()
            .output_preview
            .is_empty());
        assert_eq!(
            terminal.command_zones.back().unwrap().output_preview,
            "RIGHT"
        );
    }

    #[test]
    fn capped_prefix_never_becomes_a_folded_tail_preview() {
        let template = fixture(80, 16).command_zones[0].clone();
        for last in ['x', 'é', '界', '🦀'] {
            // Stay within the terminal's 512-row allocation limit. Two-byte
            // cells let the fixture reach the byte cap without oversized grids.
            let mut terminal = TerminalState::new(1024, 512);
            assert_eq!(terminal.vt.screen.grid.rows(), 512);
            for row in 0..511 {
                for cell in &mut terminal.vt.screen.grid[row] {
                    cell.character = 'é';
                }
            }
            for cell in &mut terminal.vt.screen.grid[511][..768] {
                cell.character = 'é';
            }
            terminal.vt.screen.grid[511][768].character = last;
            // 511 * (2048 + newline) + 768 * 2 == CAP - 1 bytes.
            // One ASCII scalar fits exactly; a multibyte final scalar does not.
            let capture = terminal
                .capture_zone_output(0, 512, 0)
                .0
                .expect("nonempty normalized output");
            assert_eq!(capture.1, last != 'x');
            if last == 'x' {
                assert_eq!(capture.0.len(), TerminalState::ZONE_OUTPUT_CAP_BYTES);
            } else {
                assert!(!capture.0.ends_with(last));
                assert!(!crate::fold_preview::from_plain(&capture.0).is_empty());
            }
            let mut zone = template.clone();
            zone.captured_output = Some(capture.clone());
            terminal.push_command_zone(zone);
            let stored = terminal.command_zones.back().unwrap();
            assert_eq!(
                stored.captured_output.as_ref(),
                Some(&capture),
                "copy/search data is unchanged"
            );
            assert_eq!(
                stored.output_preview,
                if capture.1 {
                    String::new()
                } else {
                    crate::fold_preview::from_plain(&capture.0)
                }
            );
        }
    }

    fn normal() -> ProjectionPolicy {
        let mut policy = ProjectionPolicy::new();
        assert!(policy.set_block_spacing(true));
        policy
    }

    fn spacer_count(plan: &ProjectionPlan) -> usize {
        plan.rows
            .iter()
            .filter(|row| matches!(row.kind, ProjectedRowKind::BlockSpacer { .. }))
            .count()
    }

    fn native() -> ProjectionPolicy {
        let mut policy = normal();
        policy.set_native_chrome(true, 5);
        policy
    }

    #[test]
    fn native_chrome_preserves_raw_cells_and_places_status_before_active_prompt() {
        for compact in [false, true] {
            let mut terminal = fixture(80, 30);
            let raw = terminal.vt.screen.grid.to_vec();
            let cursor = terminal.get_cursor_pos();
            let mut policy = native();
            policy.set_block_spacing(!compact);
            let view = terminal.get_projected_viewport_with_policy(true, &policy, 0);
            assert_eq!(terminal.vt.screen.grid.to_vec(), raw);
            assert_eq!(terminal.get_cursor_pos(), cursor);
            assert_eq!(view.cells().len(), 30);
            let status: Vec<_> = view
                .row_kinds()
                .iter()
                .enumerate()
                .filter_map(|(i, kind)| {
                    matches!(
                        kind,
                        ProjectedRowKind::BlockChrome {
                            boundary: ChromeBoundary {
                                kind: ChromeKind::Organism,
                                ..
                            },
                            ..
                        }
                    )
                    .then_some(i)
                })
                .collect();
            assert_eq!(status.len(), 5);
            let prompt = terminal
                .raw_row_id_at_absolute(terminal.live_prompt_row().unwrap())
                .unwrap();
            assert_eq!(view.raw_row_view_bounds(prompt).unwrap().0, status[4] + 1);
            assert_eq!(
                view.row_kinds()
                    .iter()
                    .filter(|kind| matches!(
                        kind,
                        ProjectedRowKind::BlockChrome {
                            boundary: ChromeBoundary {
                                kind: ChromeKind::Header { .. },
                                ..
                            },
                            ..
                        }
                    ))
                    .count(),
                2
            );
            for row in 0..view.cells().len() {
                if matches!(view.row_kinds()[row], ProjectedRowKind::BlockChrome { .. }) {
                    assert_eq!(view.view_row_absolute(row), None);
                    assert_eq!(view.view_to_raw(ViewportCell { row, col: 0 }), None);
                }
            }
        }
    }

    #[test]
    fn native_chrome_copy_crosses_headers_and_status_without_synthetic_newlines() {
        let mut terminal = fixture(80, 30);
        let view = terminal.get_projected_viewport_with_policy(true, &native(), 0);
        let left = view
            .cells()
            .iter()
            .position(|row| row[0].character == 'L')
            .unwrap();
        let right = view
            .cells()
            .iter()
            .position(|row| row[0].character == 'R')
            .unwrap();
        terminal.start_selection_in_projection(&view, (left, 0), SelectionMode::Normal);
        terminal.update_selection_in_projection(&view, (right, 4));
        let copied = terminal.copy_selection().unwrap();
        assert_eq!(copied.lines().count(), 3, "{copied:?}");
        assert!(!copied.contains("\n\n"));
        assert!(!copied.contains("ASCII organism"));
        for (row, cells) in view.cells().iter().enumerate() {
            for col in 0..cells.len() {
                if let Some(raw) = view.view_to_raw(ViewportCell { row, col }) {
                    assert_eq!(view.raw_to_view(raw), Some(ViewportCell { row, col }));
                }
            }
        }
    }

    #[test]
    fn native_chrome_empty_prompt_tail_and_occupied_tail_fail_closed() {
        let mut terminal = TerminalState::new(80, 30);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        let view = terminal.get_projected_viewport_with_policy(true, &native(), 0);
        assert!(matches!(
            view.row_kinds()[0],
            ProjectedRowKind::BlockChrome { line: 0, .. }
        ));
        assert_eq!(view.cells()[5][0].character, '$');
        assert_eq!(terminal.vt.screen.grid.rows(), 30);
        terminal.vt.screen.grid[29][0].flags.set_dim(true);
        assert_eq!(terminal.native_chrome_tail_rows(&native()), 0);
        terminal.vt.screen.grid[29][0] = TerminalCell::default();
        terminal.vt.screen.cursor_row = 28;
        assert_eq!(terminal.native_chrome_tail_rows(&native()), 1);
    }

    #[test]
    fn native_chrome_never_reclaims_blank_cells_under_kitty_graphics() {
        let mut terminal = TerminalState::new(80, 30);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        assert!(terminal.native_chrome_tail_rows(&native()) > 0);
        terminal.process_input(b"\x1b[29;1H\x1b_Gf=32,s=1,v=1,a=T,i=51;AQIDBA==\x1b\\\x1b[1;3H");
        assert!(!terminal.kitty_graphics.get_placements().is_empty());
        assert_eq!(terminal.native_chrome_tail_rows(&native()), 0);
    }

    #[test]
    fn native_chrome_keeps_default_blank_soft_wrap_continuation() {
        let mut terminal = TerminalState::new(24, 20);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07\x1b[19;1H");
        terminal.process_input(b"                         ");
        assert_eq!(terminal.vt.screen.grid[19][0].character, ' ');
        assert_ne!(terminal.vt.screen.grid[19][0], TerminalCell::default());
        // Printed spaces now retain occupancy metadata. Erase the continuation
        // explicitly so this fixture still probes a truly default blank row.
        terminal.process_input(b"\x1b[20;1H\x1b[2K");
        terminal.process_input(b"\x1b[1;3H");
        assert!(terminal.vt.screen.grid.row_wrapped[18]);
        assert!(terminal.vt.screen.grid[19]
            .iter()
            .all(|cell| *cell == TerminalCell::default()));
        assert_eq!(terminal.native_chrome_tail_rows(&native()), 0);
        let raw = terminal.raw_row_id_at_absolute(19).unwrap();
        let plan = terminal.collapsed_projection_plan(24, &native());
        assert!(plan.raw_row_document_row(raw).is_some());
    }

    #[test]
    fn native_chrome_collapse_toggle_modes_and_scroll_anchor_use_raw_identity() {
        let mut terminal = fixture(40, 16);
        let mut policy = native();
        let zone = terminal.command_zones[0].id;
        let mut state = ProjectionViewState::new();
        let first = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        let plan = terminal
            .cached_collapsed_projection_plan(40, &policy)
            .unwrap();
        let status = plan
            .rows
            .iter()
            .position(|row| {
                matches!(
                    row.kind,
                    ProjectedRowKind::BlockChrome {
                        boundary: ChromeBoundary {
                            kind: ChromeKind::Organism,
                            ..
                        },
                        line: 1
                    }
                )
            })
            .unwrap();
        let anchor = match plan.rows[status].kind {
            ProjectedRowKind::BlockChrome { boundary, line } => {
                ProjectedTopAnchor::Chrome { boundary, line }
            }
            _ => unreachable!(),
        };
        assert_eq!(plan.document_row_for_anchor(anchor), Some(status));
        drop(plan);
        policy.collapse(zone);
        let collapsed = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert!(collapsed.effective_collapsed().contains(&zone));
        let full = terminal
            .cached_collapsed_projection_plan(40, &policy)
            .unwrap();
        assert!(full.rows.iter().map(|row| &row.kind).any(|kind| matches!(kind, ProjectedRowKind::BlockChrome { boundary: ChromeBoundary { kind: ChromeKind::Header { zone_id }, .. }, .. } if *zone_id == zone)));
        policy.set_native_chrome(true, 0);
        let hidden = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert!(!hidden.row_kinds().iter().any(|kind| matches!(
            kind,
            ProjectedRowKind::BlockChrome {
                boundary: ChromeBoundary {
                    kind: ChromeKind::Organism,
                    ..
                },
                ..
            }
        )));
        let bypass = terminal.get_projected_viewport_with_state(false, &policy, &mut state);
        assert_eq!(bypass.mode(), ProjectionMode::Bypass);
        assert_eq!(
            first.cells().first().unwrap().len(),
            bypass.cells().first().unwrap().len()
        );
        terminal.process_input(b"\x1b[?1049hfull screen");
        assert_eq!(
            terminal
                .get_projected_viewport_with_state(true, &policy, &mut state)
                .mode(),
            ProjectionMode::Bypass
        );
    }

    #[test]
    fn native_chrome_keeps_header_when_background_output_is_fully_collapsed() {
        let mut terminal = TerminalState::new(40, 16);
        terminal.process_input(b"\x1b]133;A\x07\x1b]133;B\x07\x1b]133;C\x07background output\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07");
        let background = terminal
            .command_zones
            .iter()
            .find(|zone| zone.command.is_none())
            .unwrap()
            .id;
        let mut policy = native();
        policy.collapse(background);
        let plan = terminal.collapsed_projection_plan(40, &policy);
        assert!(plan.effective_collapsed.contains(&background));
        let header = plan.rows.iter().position(|row| matches!(row.kind,
            ProjectedRowKind::BlockChrome { boundary: ChromeBoundary { kind: ChromeKind::Header { zone_id }, .. }, .. }
                if zone_id == background)).unwrap();
        assert!(matches!(
            plan.rows[header + 1].kind,
            ProjectedRowKind::CollapsedSummary { .. }
        ));
    }

    #[test]
    fn native_chrome_streaming_plan_matches_cold_with_headers_and_status() {
        for spacing in [false, true] {
            for limit in [16, 1_000] {
                let mut terminal = fixture(40, 12);
                terminal.set_max_scrollback(limit);
                terminal.process_input(b"run\r\n\x1b]133;C\x07");
                let mut policy = native();
                policy.set_block_spacing(spacing);
                for index in 0..100 {
                    terminal.process_input(format!("output {index}\r\n").as_bytes());
                    let cold = terminal.collapsed_projection_plan(40, &policy);
                    let Some(hot) = terminal.cached_collapsed_projection_plan(40, &policy) else {
                        assert!(
                            !cold.has_transforms(),
                            "all chrome may leave retained history"
                        );
                        continue;
                    };
                    assert_eq!(hot.rows, cold.rows, "frame={index}, spacing={spacing}");
                    assert_eq!(hot.raw_rows, cold.raw_rows, "frame={index}");
                    assert_eq!(hot.raw_slice_count, cold.raw_slice_count, "frame={index}");
                    assert_eq!(hot.spacer_count, cold.spacer_count, "frame={index}");
                    assert_eq!(
                        terminal.materialize_identity_projection_plan(&hot),
                        terminal.materialize_identity_projection_plan(&cold),
                        "materialized frame={index}, spacing={spacing}"
                    );
                }
            }
        }
    }

    #[test]
    fn block_spacing_adds_real_rows_without_changing_terminal_cells_or_columns() {
        for cols in [4, 12, 80] {
            let terminal = fixture(cols, 12);
            let raw = terminal.vt.screen.grid.to_vec();
            let cursor = terminal.get_cursor_pos();
            let history = terminal.scrollback.len();
            let identity = terminal.identity_projection_plan(cols);
            let spaced = terminal.collapsed_projection_plan(cols, &normal());
            assert_eq!(spacer_count(&spaced), 2, "width={cols}");
            assert_eq!(spaced.rows.len(), identity.rows.len() + 2);
            let materialized = terminal.materialize_identity_projection_plan(&spaced);
            let real: Vec<_> = spaced
                .rows
                .iter()
                .zip(materialized)
                .filter_map(|(row, cells)| {
                    if matches!(row.kind, ProjectedRowKind::BlockSpacer { .. }) {
                        assert!(row.raw_slices.is_empty());
                        assert!(row.row_source.is_none());
                        assert!(cells.iter().all(|cell| *cell == TerminalCell::default()));
                        None
                    } else {
                        Some(cells)
                    }
                })
                .collect();
            assert_eq!(
                real,
                terminal.materialize_identity_projection_plan(&identity)
            );
            assert_eq!(terminal.vt.screen.grid.to_vec(), raw);
            assert_eq!(terminal.get_cursor_pos(), cursor);
            assert_eq!(terminal.scrollback.len(), history);
            assert_eq!(spaced.cols, cols);
        }
    }

    #[test]
    fn block_spacing_cells_have_no_mouse_link_search_or_selection_origin() {
        let mut terminal = fixture(24, 8);
        let policy = normal();
        let view = terminal.get_projected_viewport_with_policy(true, &policy, usize::MAX);
        let gap = view
            .row_kinds()
            .iter()
            .position(|row| matches!(row, ProjectedRowKind::BlockSpacer { .. }))
            .unwrap();
        for col in 0..24 {
            assert_eq!(view.view_to_raw(ViewportCell { row: gap, col }), None);
            assert_eq!(view.view_row_absolute(gap), None);
        }
        terminal.start_selection_in_projection(&view, (gap, 0), SelectionMode::Normal);
        assert!(!terminal.has_text_selection());
        let left = view
            .cells()
            .iter()
            .position(|row| row[0].character == 'L')
            .unwrap();
        let right = view
            .cells()
            .iter()
            .position(|row| row[0].character == 'R')
            .unwrap();
        terminal.start_selection_in_projection(&view, (left, 0), SelectionMode::Normal);
        terminal.update_selection_in_projection(&view, (right, 4));
        let copied = terminal.copy_selection().unwrap();
        assert_eq!(copied.lines().count(), 3, "{copied:?}");
        assert!(copied.starts_with("LEFT中"));
        assert!(copied.ends_with("RIGHT"));
        assert!(!copied.contains("\n\n"));
        for (row, cells) in view.cells().iter().enumerate() {
            for (col, cell) in cells.iter().enumerate() {
                if let Some(raw) = view.view_to_raw(ViewportCell { row, col }) {
                    assert_eq!(view.raw_to_view(raw), Some(ViewportCell { row, col }));
                    if cell.character == 'L' {
                        assert!(!cell.hyperlink_id.is_none(), "OSC 8 survives the transform");
                    }
                }
            }
        }
    }

    #[test]
    fn block_spacing_collapse_and_density_changes_keep_semantic_boundaries() {
        let mut terminal = fixture(24, 8);
        let mut policy = normal();
        let zone = terminal.command_zones[0].id;
        policy.collapse(zone);
        let collapsed = terminal.collapsed_projection_plan(24, &policy);
        assert_eq!(spacer_count(&collapsed), 2);
        assert!(collapsed.effective_collapsed.contains(&zone));
        policy.set_block_spacing(false);
        let compact = terminal.collapsed_projection_plan(24, &policy);
        assert_eq!(spacer_count(&compact), 0);
        assert_eq!(compact.effective_collapsed, collapsed.effective_collapsed);
        assert_eq!(compact.rows.len() + 2, collapsed.rows.len());
        assert!(
            !policy.set_block_spacing(false),
            "repeated toggle is a no-op"
        );
        policy.expand(zone);
        assert!(policy.is_identity());
        let identity = terminal.get_projected_viewport_with_policy(true, &policy, 0);
        assert!(identity.uses_identity_fast_path());
    }

    #[test]
    fn block_spacing_top_gap_anchor_survives_streaming_and_compact_toggle() {
        let mut terminal = fixture(24, 4);
        let mut policy = normal();
        let mut state = ProjectionViewState::new();
        let first = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        let plan = terminal
            .cached_collapsed_projection_plan(24, &policy)
            .unwrap();
        let gap = plan
            .rows
            .iter()
            .position(|row| matches!(row.kind, ProjectedRowKind::BlockSpacer { .. }))
            .unwrap();
        let ProjectedRowKind::BlockSpacer { next } = plan.rows[gap].kind else {
            unreachable!()
        };
        state.set_offset(first.max_scroll_offset() - gap, &first);
        let anchored = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert_eq!(
            anchored.row_kinds()[0],
            ProjectedRowKind::BlockSpacer { next }
        );
        terminal.process_input(b"\r\nmore\r\nmore\r\n");
        let streamed = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert_eq!(
            streamed.row_kinds()[0],
            ProjectedRowKind::BlockSpacer { next }
        );
        policy.set_block_spacing(false);
        let compact = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert_eq!(
            compact.raw_row_view_bounds(next).map(|bounds| bounds.0),
            Some(0)
        );
    }

    #[test]
    fn block_spacing_bottom_follow_cursor_and_bypass_stay_native() {
        let mut terminal = fixture(24, 8);
        let policy = normal();
        let mut state = ProjectionViewState::new();
        for _ in 0..3 {
            let view = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
            let cursor = terminal.get_cursor_pos();
            let raw = terminal
                .raw_cell_origin_at_absolute(terminal.scrollback.len() + cursor.0, cursor.1)
                .unwrap();
            let mapped = view.raw_to_view(raw).unwrap();
            assert_eq!((mapped.row, mapped.col), cursor);
            assert_eq!(view.scroll_offset(), 0);
            terminal.process_input(b"\r\n");
        }
        let bypass = terminal.get_projected_viewport_with_state(false, &policy, &mut state);
        assert_eq!(bypass.mode(), ProjectionMode::Bypass);
        assert!(bypass
            .row_kinds()
            .iter()
            .all(|row| *row == ProjectedRowKind::Raw));
        terminal.process_input(b"\x1b[?1049hfull screen");
        let alt = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert_eq!(alt.mode(), ProjectionMode::Bypass);
        assert!(alt
            .row_kinds()
            .iter()
            .all(|row| *row == ProjectedRowKind::Raw));
        terminal.process_input(b"\x1b[?1049l");
        let restored = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert_eq!(restored.mode(), ProjectionMode::Transformed);
    }

    #[test]
    fn block_spacing_rejects_midrow_prompts_and_soft_wrap_joins() {
        let mut terminal = TerminalState::new(24, 8);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07one\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07prefix\x1b]133;A\x07$ ");
        assert_eq!(
            spacer_count(&terminal.collapsed_projection_plan(24, &normal())),
            0
        );
        let mut wrapped = fixture(24, 8);
        let boundary = wrapped.command_zones[1].prompt_start;
        wrapped.vt.screen.grid.row_wrapped[boundary - 1] = true;
        let plan = wrapped.collapsed_projection_plan(24, &normal());
        assert_eq!(
            spacer_count(&plan),
            1,
            "no gap in a soft-wrapped logical line"
        );
        let mut single = TerminalState::new(24, 8);
        single.process_input(b"banner\r\n\x1b]133;A\x07$ ");
        assert_eq!(
            spacer_count(&single.collapsed_projection_plan(24, &normal())),
            0,
            "no leading gap before first block"
        );
    }

    #[test]
    fn block_spacing_cache_tracks_prompt_boundaries_and_density() {
        let mut terminal = fixture(24, 8);
        let policy = normal();
        let first = terminal.get_projected_viewport_with_policy(true, &policy, 0);
        let cached = terminal.get_projected_viewport_with_policy(true, &policy, 0);
        assert!(std::sync::Arc::ptr_eq(&first, &cached));
        terminal.process_input(b"\r\n\x1b]133;A\x07$ ");
        let next = terminal.get_projected_viewport_with_policy(true, &policy, 0);
        assert_ne!(next.key(), first.key());
        assert!(!std::sync::Arc::ptr_eq(&next, &first));
        let markers =
            terminal.projected_marker_fractions(&next, &[terminal.command_zones[1].prompt_start]);
        let plan = terminal
            .cached_collapsed_projection_plan(24, &policy)
            .unwrap();
        let row = plan.raw_rows[terminal.command_zones[1].prompt_start]
            .first_view_row
            .unwrap();
        assert_eq!(markers, vec![row as f32 / plan.rows.len() as f32]);
        assert!(
            terminal.projected_marker_fractions(&first, &[0]).is_empty(),
            "stale plan never supplies markers"
        );
    }

    #[test]
    fn block_spacing_is_bounded_and_cached_with_deep_history() {
        let mut terminal = TerminalState::new(24, 8);
        for _ in 0..300 {
            terminal.process_input(
                b"\x1b]133;A\x07$ \x1b]133;B\x07x\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07",
            );
        }
        terminal.process_input(b"\x1b]133;A\x07$ ");
        assert!(terminal.spacing_prompt_rows.len() <= MAX_COMMAND_ZONES + 1);
        let policy = normal();
        PROJECTION_PLAN_BUILD_COUNT.with(|count| count.set(0));
        let first = terminal.get_projected_viewport_with_policy(true, &policy, 0);
        let plan = terminal
            .cached_collapsed_projection_plan(24, &policy)
            .unwrap();
        assert_eq!(spacer_count(&plan), MAX_COMMAND_ZONES);
        assert_eq!(
            plan.rows.len(),
            terminal.scrollback.len() + terminal.vt.screen.grid.rows() + MAX_COMMAND_ZONES
        );
        for _ in 0..8 {
            let cached = terminal.get_projected_viewport_with_policy(true, &policy, 0);
            assert!(std::sync::Arc::ptr_eq(&first, &cached));
        }
        PROJECTION_PLAN_BUILD_COUNT.with(|count| assert_eq!(count.get(), 1));
    }
    #[test]
    fn block_spacing_ineffective_policy_still_reveals_offscreen_history() {
        for prefix in ["", "\x1b]133;A\x07$ "] {
            let mut terminal = TerminalState::new(24, 4);
            terminal.process_batch(prefix.as_bytes());
            terminal.process_batch(b"needle\r\n");
            let origin = terminal.raw_cell_origin_at_absolute(0, 0).unwrap();
            terminal.process_batch("filler\r\n".repeat(20).as_bytes());
            let policy = normal();
            let mut state = ProjectionViewState::new();
            let before = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
            assert!(before.is_identity());
            assert!(before.raw_to_view(origin).is_none());
            assert!(terminal.reveal_raw_cell_in_projection(&policy, &mut state, origin));
            let after = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
            assert!(after.raw_to_view(origin).is_some());
        }
    }

    #[test]
    fn block_spacing_streaming_deep_history_measurement() {
        for (limit, native_headers) in [
            (50_000, false),
            (100_000, false),
            (50_000, true),
            (100_000, true),
        ] {
            let mut terminal = TerminalState::new(80, 24);
            terminal.set_max_scrollback(limit);
            terminal.process_batch("history\r\n".repeat(50_030).as_bytes());
            for _ in 0..2 {
                terminal.process_batch(
                    b"\x1b]133;A\x07$ \x1b]133;B\x07x\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07",
                );
            }
            terminal.process_batch(b"\x1b]133;A\x07$ \x1b]133;B\x07stream\r\n\x1b]133;C\x07");
            let policy = if native_headers {
                let mut policy = ProjectionPolicy::new();
                policy.set_native_chrome(true, 0);
                policy
            } else {
                normal()
            };
            let mut state = ProjectionViewState::new();
            let started = std::time::Instant::now();
            terminal.get_projected_viewport_with_state(true, &policy, &mut state);
            let cold = started.elapsed();
            PROJECTION_PLAN_BUILD_COUNT.with(|count| count.set(0));
            PROJECTION_HISTORY_LAYOUT_ROWS.with(|count| count.set(0));
            let started = std::time::Instant::now();
            for _ in 0..20 {
                terminal.process_batch(b"streaming\r\n");
                let view = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
                assert_eq!(view.scroll_offset(), 0);
                assert_eq!(view.mode(), ProjectionMode::Transformed);
            }
            let elapsed = started.elapsed();
            let builds = PROJECTION_PLAN_BUILD_COUNT.with(|count| count.get());
            let layouts = PROJECTION_HISTORY_LAYOUT_ROWS.with(|count| count.get());
            eprintln!("Frost spacing 50k history limit={limit} native_headers={native_headers}: cold={cold:?}, 20 streaming frames={elapsed:?}, full builds={builds}, history layouts={layouts}");
            assert_eq!(
                builds, 0,
                "ordinary streaming must not replan the whole history"
            );
            assert_eq!(
                layouts, 20,
                "one appended layout per frame at and below the cap"
            );
        }
    }

    fn assert_spacing_plan_matches_cold(terminal: &mut TerminalState, policy: &ProjectionPolicy) {
        let cold = terminal.collapsed_projection_plan(terminal.vt.screen.grid.row_len(), policy);
        let Some(warm) =
            terminal.cached_collapsed_projection_plan(terminal.vt.screen.grid.row_len(), policy)
        else {
            assert_eq!(spacer_count(&cold), 0);
            assert!(cold.effective_collapsed.is_empty());
            return;
        };
        assert_eq!(warm.rows, cold.rows);
        assert_eq!(warm.raw_rows, cold.raw_rows);
        assert_eq!(warm.raw_slice_count, cold.raw_slice_count);
        assert_eq!(warm.spacer_count, cold.spacer_count);
        assert_eq!(
            terminal.materialize_identity_projection_plan(&warm),
            terminal.materialize_identity_projection_plan(&cold)
        );
    }

    #[test]
    fn block_spacing_streaming_matches_cold_on_eviction_wrap_resize_and_lifecycle() {
        for (limit, native_headers) in [(16, false), (1_000, false), (16, true), (1_000, true)] {
            let mut terminal = fixture(24, 8);
            terminal.set_max_scrollback(limit);
            let mut policy = if native_headers {
                let mut policy = ProjectionPolicy::new();
                policy.set_native_chrome(true, 0);
                policy
            } else {
                normal()
            };
            terminal.process_batch(b"stream\r\n\x1b]133;C\x07");
            assert_spacing_plan_matches_cold(&mut terminal, &policy);
            for frame in 0..40 {
                terminal.process_batch(b"row\r\n");
                assert_spacing_plan_matches_cold(&mut terminal, &policy);
                if frame == 10 {
                    terminal.process_batch("wide 中 wrapped content ".repeat(8).as_bytes());
                    terminal.process_batch(b"\r\n");
                    assert_spacing_plan_matches_cold(&mut terminal, &policy);
                }
            }
            terminal.process_batch(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ");
            // At a tiny cap all preceding safe starts may be evicted, making
            // spacing ineffective; the large fixture keeps a transformed plan.
            if terminal
                .cached_collapsed_projection_plan(24, &policy)
                .is_some()
            {
                assert_spacing_plan_matches_cold(&mut terminal, &policy);
                terminal.on_resize(12, 6);
                assert_spacing_plan_matches_cold(&mut terminal, &policy);
                if let Some(zone) = terminal
                    .command_zones
                    .iter()
                    .find(|zone| !zone.rows_evicted)
                {
                    policy.collapse(zone.id);
                    assert_spacing_plan_matches_cold(&mut terminal, &policy);
                }
            }
        }
    }
    #[test]
    fn block_spacing_caches_ineffective_reflow_boundaries() {
        let mut terminal = TerminalState::new(8, 4);
        terminal.process_batch(
            b"\x1b]133;A\x07$ \x1b]133;B\x07x\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07",
        );
        terminal.process_batch(b"\x1b]133;A\x07$ \x1b]133;B\x07very-long-command\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07");
        terminal.process_batch("filler\r\n".repeat(10).as_bytes());
        let policy = normal();
        assert!(!terminal.block_spacing_boundaries(true).is_empty());
        PROJECTION_PLAN_BUILD_COUNT.with(|count| count.set(0));
        // Query a wider history projection: the second header joins its own
        // wrapped raw suffix, so it is intentionally not a standalone start.
        for _ in 0..8 {
            assert!(terminal
                .cached_collapsed_projection_plan(40, &policy)
                .is_none());
        }
        PROJECTION_PLAN_BUILD_COUNT.with(|count| assert_eq!(count.get(), 1));
    }
}

#[cfg(test)]
mod unicode_width_023_host_tests {
    // Candidate: production host state regressions, not native GUI acceptance.
    #[test]
    fn unicode_023_halfwidth_marks_occupy_independent_cells() {
        for input in ["\u{ff9e}\u{ff9f}", "ﾊﾟｸﾞ"] {
            let bytes = input.as_bytes();
            for split in 0..=bytes.len() {
                let mut terminal = super::TerminalState::new(8, 3);
                terminal.process_input(&bytes[..split]);
                terminal.process_input(&bytes[split..]);
                assert_eq!(
                    (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col),
                    (0, input.chars().count())
                );
                for (col, ch) in input.chars().enumerate() {
                    let cell = &terminal.vt.screen.grid[0][col];
                    assert_eq!(cell.character, ch, "split {split} col {col}");
                    assert!(!cell.flags.wide() && !cell.flags.wide_continuation());
                }
            }
        }
    }

    #[test]
    fn unicode_023_halfwidth_marks_wrap_and_backspace_by_cell() {
        let input = "ab\u{ff9e}\u{ff9f}Z";
        for split in 0..=input.len() {
            let mut terminal = super::TerminalState::new(4, 3);
            terminal.process_input(&input.as_bytes()[..split]);
            terminal.process_input(&input.as_bytes()[split..]);
            assert_eq!(terminal.vt.screen.grid[0][2].character, '\u{ff9e}');
            assert_eq!(terminal.vt.screen.grid[0][3].character, '\u{ff9f}');
            assert_eq!(terminal.vt.screen.grid[1][0].character, 'Z');
            assert_eq!(
                (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col),
                (1, 1)
            );
            terminal.process_input(b"\x08Q");
            assert_eq!(terminal.vt.screen.grid[1][0].character, 'Q');
            assert_eq!(
                (terminal.vt.screen.cursor_row, terminal.vt.screen.cursor_col),
                (1, 1)
            );
        }
    }
}

#[cfg(test)]
#[path = "terminal/ris_oracles.rs"]
mod ris_oracles;

#[cfg(test)]
#[path = "terminal/graphic_write_oracles.rs"]
mod graphic_write_oracles;

#[cfg(test)]
#[path = "terminal/osc52_oracles.rs"]
mod osc52_oracles;

#[cfg(test)]
#[path = "terminal/ascii_batch_oracles.rs"]
mod ascii_batch_oracles;

#[cfg(test)]
#[path = "terminal/osc5522_oracles.rs"]
mod osc5522_oracles;

#[cfg(test)]
#[path = "terminal/frost_control_oracles.rs"]
mod frost_control_oracles;

impl jterm_engine::frost_csi::FrostCsiHost for TerminalState {
    fn focused(&self) -> bool {
        self.host_input_focused
    }

    fn track_legacy_erase_mutations(&self) -> bool {
        !self.vt.screen.use_alt_buffer
            && !self.finished_output_owners.is_empty()
            && self
                .vt
                .screen
                .grid
                .row_ids()
                .iter()
                .any(|id| self.finished_output_owners.contains_key(id))
    }

    fn csi_state(&mut self) -> (&mut ScreenState, &mut ProtocolState) {
        (&mut self.vt.screen, &mut self.vt.protocol)
    }
    fn allow_alt_archive(&self) -> bool {
        self.vt.sync_output.active && !self.inline_cli_owner_active()
    }
    fn background_is_dark(&self) -> bool {
        self.default_background_is_dark()
    }
    fn graphic_width(ch: char) -> usize {
        crate::char_width::cached_char_width(ch)
    }
    fn csi_effect(&mut self, effect: jterm_engine::frost_csi::FrostCsiEffect<'_>) {
        use jterm_engine::display_erase::DisplayEraseStep;
        use jterm_engine::frost_csi::FrostCsiEffect;
        use jterm_engine::region_ops::RegionStep;
        use jterm_engine::semantics::Effect;
        #[cfg(test)]
        frost_csi_oracles::observe(
            self,
            match &effect {
                FrostCsiEffect::ModifierNotice { .. } => "modifier",
                FrostCsiEffect::Local { .. } => "local",
                FrostCsiEffect::Erase(_) => "erase",
                FrostCsiEffect::EraseScreen => "erase-screen",
                FrostCsiEffect::EraseSavedLines => "erase-saved",
                FrostCsiEffect::Region(_) => "region",
                FrostCsiEffect::Mode(_) => "mode",
                FrostCsiEffect::Graphic(_) => "graphic",
                FrostCsiEffect::Window(_) => "window",
                FrostCsiEffect::Reply(_) => "reply",
                FrostCsiEffect::VersionReply => "version",
            },
        );
        match effect {
            #[cfg(not(debug_assertions))]
            FrostCsiEffect::ModifierNotice { .. } => {}
            #[cfg(debug_assertions)]
            FrostCsiEffect::ModifierNotice {
                command,
                value,
                previous,
            } => {
                crate::debug_log!(
                    "{}={} previous={}",
                    if command == 'f' {
                        "[XTFMTKEYS] formatOtherKeys"
                    } else {
                        "[XTMODKEYS] modifyOtherKeys"
                    },
                    value,
                    previous
                );
            }
            FrostCsiEffect::Local {
                effect,
                command,
                prefix: _prefix,
            } => match effect {
                Effect::Reply(bytes) => {
                    if command == 'c' {
                        crate::debug_log!("[DA] device attributes request prefix={_prefix:?}");
                    }
                    self.output_buffer.extend(bytes);
                }
                Effect::GlobalBackground(color) => self.global_bg = color,
                Effect::Row(mutation) => self.apply_content_mutation(mutation),
                Effect::CursorReposition { .. } | Effect::Bell => {
                    unreachable!("Frost local CSI produced an unexpected effect")
                }
            },
            FrostCsiEffect::Erase(step) => match step {
                DisplayEraseStep::ScreenErased => self.inline_cli_screen_erased(),
                DisplayEraseStep::Mutations(effects) => {
                    for effect in effects {
                        self.apply_content_mutation(effect);
                    }
                }
                DisplayEraseStep::DirtyRows(rows) => {
                    self.mark_rows_dirty(*rows.start(), *rows.end())
                }
            },
            FrostCsiEffect::EraseScreen => self.clear_screen_no_home(),
            FrostCsiEffect::EraseSavedLines => self.erase_saved_lines(),
            FrostCsiEffect::Region(step) => match step {
                RegionStep::Scroll {
                    mutation,
                    frost_capture,
                    allow_alt_scrollback,
                    ..
                } => {
                    self.mark_rows_dirty(mutation.top, mutation.bottom);
                    if let Some(line) = frost_capture {
                        self.push_scrollback_compressed_with_options(line, allow_alt_scrollback);
                        if !self.vt.screen.use_alt_buffer
                            && mutation.bottom + 1 == self.vt.screen.grid.rows()
                        {
                            self.full_screen_scroll_revision =
                                self.full_screen_scroll_revision.wrapping_add(1);
                        }
                    }
                }
                RegionStep::Lines { dirty, .. } => {
                    self.mark_rows_dirty(*dirty.start(), *dirty.end())
                }
            },
            FrostCsiEffect::Mode(effect) => {
                self.apply_mode_effect(effect);
                #[cfg(test)]
                mode_command_oracles::observe(self);
            }
            FrostCsiEffect::Graphic(effect) => self.apply_graphic_step(effect),
            FrostCsiEffect::Window(params) => self.handle_window_ops(params),
            FrostCsiEffect::Reply(bytes) => self.output_buffer.extend(bytes),
            FrostCsiEffect::VersionReply => {
                crate::debug_log!("[XTVERSION] report terminal version request");
                self.output_buffer.extend_from_slice(XTERM_VERSION_RESPONSE);
            }
        }
    }
}
#[cfg(test)]
#[path = "terminal/frost_csi_oracles.rs"]
mod frost_csi_oracles;

#[cfg(test)]
#[path = "terminal/sync_output_oracles.rs"]
mod sync_output_oracles;

impl jterm_engine::native_terminal::NativeTerminalHost for TerminalState {
    fn native_terminal(&mut self) -> &mut jterm_engine::native_terminal::NativeTerminal {
        &mut self.vt
    }
    fn idle_capture_active(&self) -> bool {
        self.idle_background_capture_active()
    }
    fn permits_frost_edge_growth(&self, row: RawRowId) -> bool {
        // Initial physical-wrap scope is deliberately ownerless. This check is
        // made before the provisional narrow print as well as before commit:
        // checking empty maps only after that print could miss provenance it
        // already invalidated. Active shell geometry needs its own undo proof.
        self.native_wrap_growth_enabled
            && self.native_rich_enabled
            && !self.vt.screen.use_alt_buffer
            && self.vt.screen.grid.raw_row_id(self.vt.screen.cursor_row) == Some(row)
            && matches!(self.current_zone_state, ZoneState::Idle)
            && self.idle_background_output.is_none()
            && !self.inline_cli_owner_active()
            && self.finished_output_provenance.is_empty()
            && self.finished_output_owners.is_empty()
            && self.kitty_graphics.placements_on(false).next().is_none()
            && self.kitty_graphics.placements_on(true).next().is_none()
    }
    fn commit_frost_edge_growth(
        &mut self,
        growth: jterm_engine::native_terminal::FrostEdgeGrowth<'_>,
    ) -> Result<bool, jterm_engine::native_graphemes::AdmissionError> {
        if !self.native_wrap_growth_enabled {
            return Ok(false);
        }
        // Actual TerminalState callbacks are synchronous and non-reentrant:
        // Wrap performs canonical cursor/scroll/archive; Idle changes host
        // metadata only; Written marks dirty/provenance/echo. No foreign VT
        // mutation or user callback occurs between undo and wide annotation.
        // The core revalidates the ownerless permit before restoring source.
        growth.commit(self)
    }
    fn native_effect(&mut self, effect: jterm_engine::native_terminal::NativeEffect<'_>) {
        use jterm_engine::native_terminal::NativeEffect;
        match effect {
            NativeEffect::AbandonApc => self.kitty_graphics.abort_pending_transfer(),
            NativeEffect::Graphic(effect) => self.apply_graphic_step(effect),
            NativeEffect::Ascii(effect) => self.apply_ascii_step(effect),
            NativeEffect::FrostState(effect) => self.apply_frost_state_effect(effect),
            NativeEffect::Osc {
                payload,
                bel_terminated,
                packet_end,
            } => self.handle_osc_payload(payload, bel_terminated, packet_end),
            NativeEffect::KittyApc(payload) => self.handle_kitty_graphics_apc(payload),
            NativeEffect::RejectApc { recovery, reason } => {
                self.kitty_graphics.reject_graphics_payload(
                    recovery,
                    match reason {
                        RejectReason::Cancelled => "Kitty graphics APC was cancelled",
                        RejectReason::TooLarge => {
                            "Kitty graphics APC exceeded the parser size limit"
                        }
                    },
                );
                self.output_buffer
                    .extend_from_slice(&self.kitty_graphics.take_responses());
            }
            NativeEffect::ObserveTakeover => self.note_chat_native_takeover(),
            NativeEffect::CaptureBytes(raw) => self.append_idle_background_bytes(&raw),
            NativeEffect::Local(_)
            | NativeEffect::Vertical(_)
            | NativeEffect::CursorReposition { .. }
            | NativeEffect::Reset
            | NativeEffect::Alignment => unreachable!("Ember-only native effect"),
        }
    }
}

#[cfg(test)]
mod retained_output_content_tests {
    use super::*;
    fn completed(payload: &[u8]) -> (TerminalState, u64) {
        let mut t = TerminalState::new(20, 4);
        t.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07");
        t.process_input(payload);
        t.process_input(b"\x1b]133;D;0\x07");
        let id = t.command_zones.back().unwrap().id;
        assert!(t.finished_output_range(id).is_some());
        (t, id)
    }
    fn coherent(t: &TerminalState) {
        for (row, owners) in &t.finished_output_owners {
            assert!(!owners.is_empty());
            for owner in owners {
                assert!(t.finished_output_provenance[&owner.zone_id]
                    .row_ids
                    .contains(row));
            }
        }
    }
    #[test]
    fn content_edits_invalidate_live_ranges_but_keep_captured_output() {
        for edit in [
            b"\x1b[1;6HZ".as_slice(),
            b"\x1b[1;6;1;8$z",
            b"\x1b[88;1;6;1;8$x",
            b"\x1b[1;6H\x1b[K",
            b"\x1b[1;6H\x1b[X",
            b"\x1b[1;6H\x1b[@",
            b"\x1b[1;6H\x1b[P",
            b"\x1b[1;6H\x1b[J",
            b"\x1b[1;8H\x1b[1J",
            b"\x1b[1;6H\x1b[1'}",
            b"\x1b#8",
            b"\x1b[2J",
        ] {
            let (mut t, id) = completed(b"OUT");
            let captured = t.zone_output_text_capped(id).unwrap();
            t.process_input(edit);
            assert_eq!(t.finished_output_range(id), None, "edit {edit:?}");
            assert_eq!(
                t.zone_output_text_capped(id),
                Some(captured),
                "archive {edit:?}"
            );
            assert!(t
                .finished_output_owners
                .values()
                .flatten()
                .all(|o| o.zone_id != id));
            coherent(&t);
        }
    }
    #[test]
    fn style_cursor_protection_and_same_row_neighbors_keep_their_ranges() {
        let (mut t, first) = completed(b"\x1b[1\"qOUT\x1b[0\"q");
        let first_range = t.finished_output_range(first).unwrap();
        t.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07NEXT\x1b]133;D;0\x07");
        let second = t.command_zones.back().unwrap().id;
        let second_range = t.finished_output_range(second).unwrap();
        t.process_input(b"\x1b[2*x\x1b[1;1;1;20;1$r\x1b[1;6H\x1b[?2K");
        assert_eq!(t.finished_output_range(first), Some(first_range));
        assert_eq!(
            t.finished_output_range(second),
            None,
            "unprotected neighbor erased"
        );
        // A separate ordinary same-row suffix mutation must not invalidate OUT.
        t.process_input(b"\x1b[1;10HZ");
        assert_eq!(t.finished_output_range(first), Some(first_range));
        assert_ne!(first_range, second_range);
        t.process_input(b"\x1b[1;6HX");
        assert_eq!(t.finished_output_range(first), None);
        coherent(&t);
    }
    #[test]
    fn provenance_replacement_clears_same_count_projection_caches() {
        let (mut t, id) = completed(b"OUT");
        let mut policy = ProjectionPolicy::new();
        policy.collapse(id);
        t.cached_collapsed_projection_plan(20, &policy);
        t.get_projected_viewport_with_policy(true, &policy, 0);
        assert!(t.projection_plan_cache.is_some());
        let count = t.finished_output_provenance.len();
        let provenance = t.finished_output_provenance[&id].clone();
        t.register_finished_output_provenance(id, provenance);
        assert_eq!(t.finished_output_provenance.len(), count);
        assert!(t.projection_plan_cache.is_none());
        assert!(t.projected_viewport_cache.is_none());
        coherent(&t);
    }

    #[test]
    fn line_insertion_and_deletion_keep_a_contiguous_output_owner() {
        let (mut terminal, id) = completed(b"OUT");
        let range = terminal.finished_output_range(id).unwrap();
        let captured = terminal.zone_output_text_capped(id).unwrap();
        let revision = terminal.vt.screen.grid.identity_revision();
        let mut policy = ProjectionPolicy::new();
        assert!(policy.collapse(id));
        terminal.cached_collapsed_projection_plan(20, &policy);

        terminal.process_input(b"\x1b[1;1H\x1b[L");
        assert_ne!(terminal.vt.screen.grid.identity_revision(), revision);
        assert_eq!(terminal.vt.screen.grid.raw_row_id(1), Some(range.start.row));
        assert_eq!(terminal.finished_output_range(id), Some(range));
        assert_eq!(terminal.zone_output_text_capped(id), Some(captured.clone()));
        let moved = terminal.resolved_collapses(&policy);
        assert_eq!(moved.len(), 1);
        assert_eq!((moved[0].start_absolute, moved[0].end_absolute), (1, 1));
        assert_eq!(moved[0].range, range);

        terminal.process_input(b"\x1b[3;1H\x1b[M");
        assert_eq!(terminal.finished_output_range(id), Some(range));
        terminal.process_input(b"\x1b[1;1H\x1b[M");
        let restored = terminal.resolved_collapses(&policy);
        assert_eq!(restored.len(), 1);
        assert_eq!(
            (restored[0].start_absolute, restored[0].end_absolute),
            (0, 0)
        );
        assert_eq!(terminal.zone_output_text_capped(id), Some(captured));
        coherent(&terminal);
    }

    #[test]
    fn missing_and_separated_output_rows_never_resolve_as_a_contiguous_owner() {
        for edit in [
            b"\x1b[2;1H\x1b[L".as_slice(), // New row between retained rows.
            b"\x1b[2;1H\x1b[M",            // Last owned row removed.
            b"\x1b[1;1H\x1b[M",            // First owned row removed.
        ] {
            let (mut terminal, id) = completed(b"ONE\r\nTWO");
            let exact = terminal.resolve_finished_output(id).unwrap();
            assert_eq!((exact.start_absolute, exact.end_absolute), (0, 1));
            let captured = terminal.zone_output_text_capped(id).unwrap();
            let mut policy = ProjectionPolicy::new();
            assert!(policy.collapse(id));
            terminal.process_input(edit);
            assert_eq!(terminal.finished_output_range(id), None, "{edit:?}");
            assert!(terminal.resolved_collapses(&policy).is_empty(), "{edit:?}");
            assert_eq!(terminal.zone_output_text_capped(id), Some(captured));
            coherent(&terminal);
        }
    }

    #[test]
    fn wide_combining_alternate_scroll_resize_and_undo_boundaries() {
        let (mut wide, id) = completed("界".as_bytes());
        wide.process_input(b"\x1b[1;7HX");
        assert_eq!(wide.finished_output_range(id), None);
        let (mut combining, id) = completed(b"e");
        combining.process_input("\u{301}".as_bytes());
        assert_eq!(combining.finished_output_range(id), None);
        let (mut t, id) = completed(b"OUT");
        let range = t.finished_output_range(id);
        t.process_input(b"\x1b[?1049h\x1b[2JX\x1b[?1049l");
        assert_eq!(t.finished_output_range(id), range);
        t.on_resize(20, 4);
        assert_eq!(t.finished_output_range(id), range);
        t.process_input(b"\x1b[4;1H\n");
        assert_eq!(
            t.finished_output_range(id),
            range,
            "row moving into history retains ownership"
        );
        t.process_input(b"\x1b[2J");
        assert_eq!(
            t.finished_output_range(id),
            range,
            "existing archived rows survive live erase"
        );
        assert_eq!(t.clear_completed_blocks(), 1);
        assert!(t.finished_output_owners.is_empty());
        assert_eq!(t.undo_clear_completed_blocks(), 1);
        assert_eq!(t.finished_output_range(id), range);
        coherent(&t);
        t.process_input(b"\x1bc");
        assert!(t.finished_output_owners.is_empty());
        let (mut changed, id) = completed(b"OUT");
        changed.on_resize(10, 4);
        assert_eq!(changed.finished_output_range(id), None);
        coherent(&changed);
    }
}

#[cfg(test)]
mod native_focus_owner_tests {
    use super::TerminalState;

    #[test]
    fn logical_focus_edges_mode_enable_and_ris_use_the_same_owner() {
        let mut terminal = TerminalState::new(20, 4);
        assert!(terminal.set_host_input_focused(true));
        assert!(terminal.get_output().is_empty());
        terminal.process_input(b"\x1b[?1004h");
        assert_eq!(terminal.get_output(), b"\x1b[I");
        assert!(!terminal.set_host_input_focused(true));
        terminal.process_input(b"\x1b[?1004h");
        assert!(terminal.get_output().is_empty());
        terminal.process_input(b"\x1b[?1004l\x1b[?1004h");
        assert_eq!(terminal.get_output(), b"\x1b[I");
        assert!(terminal.set_host_input_focused(false));
        assert_eq!(terminal.get_output(), b"\x1b[O");
        terminal.process_input(b"\x1b[?1004l\x1b[?1004h");
        assert!(terminal.get_output().is_empty());
        terminal.set_host_input_focused(true);
        assert_eq!(terminal.get_output(), b"\x1b[I");
        terminal.process_input(b"\x1bc\x1b[?1004h");
        assert_eq!(terminal.get_output(), b"\x1b[I");
        terminal.process_input(b"\x1b[?1004s\x1b[?1004l\x1b[?1004r");
        assert_eq!(terminal.get_output(), b"\x1b[I");
    }
}

#[cfg(test)]
mod hist001_snapshot_endpoints {
    use super::*;

    #[test]
    fn identity_endpoints_keep_wide_heads_in_live_and_retained_snapshots() {
        for retained in [false, true] {
            let mut terminal = TerminalState::new(12, 6);
            terminal.process_input("ABC界Z\r\nDEF界Y".as_bytes());
            if retained {
                terminal.process_input(format!("\x1b[6;1H{}", "\r\n".repeat(10)).as_bytes());
                terminal.scroll(1000);
            }
            let viewport = terminal.get_projected_viewport(false);
            let find = |needle| {
                viewport
                    .cells()
                    .iter()
                    .enumerate()
                    .find_map(|(row, cells)| {
                        cells
                            .iter()
                            .position(|cell| cell.character == needle)
                            .map(|col| (row, col))
                    })
                    .expect("the selected snapshot retains both rows")
            };
            let a = find('A');
            let d = find('D');
            let z = find('Z');
            let y = find('Y');
            let tail = (a.0, a.1 + 4);
            let other_tail = (d.0, d.1 + 4);
            assert!(viewport.cells()[tail.0][tail.1].flags.wide_continuation());
            for (start, end, mode, expected) in [
                (tail, z, SelectionMode::Normal, "界Z"),
                (a, tail, SelectionMode::Normal, "ABC界"),
                (tail, y, SelectionMode::Block, "界Z\n界Y"),
                (a, other_tail, SelectionMode::Block, "ABC界\nDEF界"),
            ] {
                terminal.start_selection_in_projection(&viewport, start, mode);
                terminal.update_selection_in_projection(&viewport, end);
                assert_eq!(
                    terminal.copy_selection().as_deref(),
                    Some(expected),
                    "retained={retained}"
                );
            }
        }
    }

    #[test]
    fn wide_head_lookup_uses_only_the_selected_snapshot() {
        let mut terminal = TerminalState::new(12, 6);
        terminal.process_input("ABC界Z".as_bytes());
        let viewport = terminal.get_projected_viewport(false);
        let selected = &viewport.cells()[0];
        assert_eq!(TerminalState::snapshot_wide_head_column(selected, 4), 3);
        terminal.process_input(b"\x1b[2J\x1b[Hnew live frame");
        assert_eq!(TerminalState::snapshot_wide_head_column(selected, 4), 3);
        assert_eq!(
            TerminalState::snapshot_wide_head_column(&terminal.vt.screen.grid[0], 4),
            4
        );
    }
}

#[cfg(test)]
mod hist001_mixed_rectangle {
    use super::*;

    fn frame(
        terminal: &mut TerminalState,
        transformed: bool,
        retained: bool,
    ) -> std::sync::Arc<ProjectedViewport> {
        if !transformed {
            return terminal.get_projected_viewport(false);
        }
        let policy = ProjectionPolicy {
            retain_identity_canvas: true,
            ..ProjectionPolicy::default()
        };
        let mut state = ProjectionViewState::new();
        let viewport = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        if retained {
            state.scroll(1000, &viewport);
        }
        let viewport = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        assert_eq!(viewport.mode(), ProjectionMode::Transformed);
        viewport
    }

    #[test]
    fn differently_placed_wide_cells_use_each_selected_rows_bounds() {
        for transformed in [false, true] {
            for retained in [false, true] {
                let mut terminal = TerminalState::new(12, 6);
                terminal.process_batch("ABC界Z\r\nDE界 Y".as_bytes());
                if retained {
                    terminal.process_batch(format!("\x1b[6;1H{}", "\r\n".repeat(10)).as_bytes());
                    terminal.scroll(1000);
                }
                let viewport = frame(&mut terminal, transformed, retained);
                let find = |needle| {
                    viewport
                        .cells()
                        .iter()
                        .enumerate()
                        .find_map(|(row, cells)| {
                            cells
                                .iter()
                                .position(|cell| cell.character == needle)
                                .map(|column| (row, column))
                        })
                        .unwrap()
                };
                let a = find('A');
                let d = find('D');
                let y = find('Y');
                for (start, end) in [((a.0, 4), y), (y, (a.0, 4))] {
                    terminal.start_selection_in_projection(&viewport, start, SelectionMode::Block);
                    terminal.update_selection_in_projection(&viewport, end);
                    assert_eq!(
                        terminal.row_selection_cols_in_projection(&viewport, a.0),
                        Some((3, 5))
                    );
                    assert_eq!(
                        terminal.row_selection_cols_in_projection(&viewport, d.0),
                        Some((2, 5))
                    );
                    assert_eq!(terminal.copy_selection().as_deref(), Some("界Z\n界 Y"));
                }
                terminal.process_batch(b"\x1b[2J\x1b[Hreplacement live rows");
                assert_eq!(
                    terminal.row_selection_cols_in_projection(&viewport, a.0),
                    None,
                    "a stale projection must not be repaired from replacement live rows"
                );
                if transformed {
                    assert_eq!(
                        terminal.copy_selection(),
                        None,
                        "stale selected plan must not copy replacement live text"
                    );
                }
            }
        }
    }

    #[test]
    fn per_row_right_edge_and_unavailable_head_never_substitute_live_cells() {
        for transformed in [false, true] {
            let mut terminal = TerminalState::new(12, 6);
            terminal.process_batch("ABC界Z\r\nDEFGY".as_bytes());
            let viewport = frame(&mut terminal, transformed, false);
            terminal.start_selection_in_projection(&viewport, (0, 0), SelectionMode::Block);
            terminal.update_selection_in_projection(&viewport, (1, 3));
            assert_eq!(
                terminal.row_selection_cols_in_projection(&viewport, 0),
                Some((0, 4))
            );
            assert_eq!(
                terminal.row_selection_cols_in_projection(&viewport, 1),
                Some((0, 3))
            );
            assert_eq!(terminal.copy_selection().as_deref(), Some("ABC界\nDEFG"));
            let flags = viewport.cells()[0][4].flags;
            assert_eq!(wide_atomic_selection_columns(0, 0, |_| Some(flags)), None);
        }
    }
}
#[cfg(test)]
#[path = "terminal/native_grapheme_stable_oracles.rs"]
mod native_grapheme_stable_oracles;

#[cfg(all(test, feature = "native-grapheme-stable"))]
#[path = "terminal/native_wrap_growth_oracles.rs"]
mod native_wrap_growth_oracles;

#[cfg(all(test, feature = "native-grapheme-stable"))]
#[path = "terminal/native_selection_clipboard_oracles.rs"]
mod native_selection_clipboard_oracles;

#[cfg(test)]
#[path = "terminal/native_provenance_merge_oracles.rs"]
mod native_provenance_merge_oracles;

#[cfg(test)]
#[path = "terminal/retained_find_work_oracles.rs"]
mod retained_find_work_oracles;

#[test]
fn switching_terminal_views_resets_only_presentation_flags() {
    use crate::config::TerminalMode;
    let mut policy = ProjectionPolicy::new();
    for previous in TerminalMode::PRESENTATIONS {
        for mode in TerminalMode::PRESENTATIONS {
            policy.set_presentation(previous);
            assert_eq!(policy.set_presentation(mode), mode != previous);
            assert_eq!(policy.retain_identity_canvas, mode == TerminalMode::Unified);
            assert_eq!(policy.native_chrome, mode.docked());
            assert_eq!(policy.chat, mode.docked());
            assert_eq!(policy.command_bubbles, mode == TerminalMode::Chat);
            assert!(!policy.set_presentation(mode));
        }
    }
}

#[cfg(test)]
mod double_click_regressions {
    use super::*;

    #[test]
    fn double_click_word_drag_shrinks_and_reverses_from_original_word() {
        let mut terminal = TerminalState::new(48, 4);
        terminal.process_input(b"zero one two three");
        let view = terminal.get_projected_viewport(true);
        terminal.select_word_in_projection(&view, 0, 6);
        assert_eq!(terminal.copy_selection().as_deref(), Some("one"));
        terminal.extend_word_selection_in_projection(&view, 0, 15);
        assert_eq!(terminal.copy_selection().as_deref(), Some("one two three"));
        terminal.extend_word_selection_in_projection(&view, 0, 10);
        assert_eq!(terminal.copy_selection().as_deref(), Some("one two"));
        terminal.extend_word_selection_in_projection(&view, 0, 1);
        assert_eq!(terminal.copy_selection().as_deref(), Some("zero one"));
        terminal.extend_word_selection_in_projection(&view, 0, 6);
        assert_eq!(terminal.copy_selection().as_deref(), Some("one"));
    }

    #[test]
    fn double_click_wide_cjk_punctuation_and_wrapped_url() {
        let mut terminal = TerminalState::new(48, 4);
        terminal.process_input("😀abc 中文测试 !!!???".as_bytes());
        let view = terminal.get_projected_viewport(true);
        for (column, expected) in [(3, "abc"), (7, "中文测试"), (16, "!!!"), (19, "???")] {
            terminal.select_word_in_projection(&view, 0, column);
            assert_eq!(
                terminal.copy_selection().as_deref(),
                Some(expected),
                "column={column}"
            );
        }
        let mut terminal = TerminalState::new(12, 7);
        terminal.process_input(b"see https://example.com/path?a=1&b=2 now");
        let view = terminal.get_projected_viewport(true);
        terminal.select_word_in_projection(&view, 2, 3);
        assert_eq!(
            terminal.copy_selection().as_deref(),
            Some("https://example.com/path?a=1&b=2")
        );
    }

    #[test]
    fn double_click_skips_only_proven_synthetic_spaces_in_a_wrapped_path() {
        let mut terminal = TerminalState::new(8, 5);
        terminal.process_input("   src/目录.rs".as_bytes());
        let view = terminal.get_projected_viewport(true);
        for (row, col) in [(0, 4), (1, 1), (1, 5)] {
            terminal.select_word_in_projection(&view, row, col);
            assert_eq!(terminal.copy_selection().as_deref(), Some("src/目录.rs"));
        }

        let mut terminal = TerminalState::new(8, 5);
        terminal.process_input("   src/ 目录.rs".as_bytes());
        let view = terminal.get_projected_viewport(true);
        terminal.select_word_in_projection(&view, 1, 1);
        assert_eq!(terminal.copy_selection().as_deref(), Some("目录.rs"));
        terminal.select_word_in_projection(&view, 0, 4);
        terminal.extend_word_selection_in_projection(&view, 1, 3);
        assert_eq!(terminal.copy_selection().as_deref(), Some("src/ 目录.rs"));
    }

    #[test]
    fn double_click_word_drag_rejects_changed_grid() {
        let mut terminal = TerminalState::new(48, 4);
        terminal.process_input(b"one two three");
        let view = terminal.get_projected_viewport(true);
        terminal.select_word_in_projection(&view, 0, 1);
        terminal.process_batch(b" changed");
        terminal.extend_word_selection_in_projection(&view, 0, 10);
        assert!(terminal.copy_selection().is_none());
    }
}
