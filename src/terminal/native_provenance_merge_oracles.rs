//! A real production history->identity viewport merge, not a model of the freezer.
use super::*;
#[test]
fn identity_merge_keeps_second_source_row_original_cluster() {
    let mut t = TerminalState::new(2, 2);
    assert!(t.enable_native_grapheme_model());
    t.process_input("AB👩\u{200d}💻\r\n\r\n".as_bytes());
    assert_eq!(t.scrollback.len(), 2);
    assert!(t.scrollback[0].is_wrapped);
    let first = t.scrollback[0].raw_row_id();
    let second = t.scrollback[1].raw_row_id();
    assert_eq!(
        t.native_grapheme_copy_columns(1, 0..2, 64).unwrap(),
        "👩\u{200d}💻",
        "core archive annotation is healthy before the product freezer"
    );
    t.on_resize(4, 2);
    t.scroll(2);
    let view = t.get_projected_viewport(true);
    let (row, col) = view
        .cells()
        .iter()
        .enumerate()
        .find_map(|(r, cells)| {
            cells
                .iter()
                .position(|c| c.character == '👩')
                .map(|c| (r, c))
        })
        .expect("merged source row must actually be visible");
    assert_eq!(col, 2);
    assert_eq!(view.cells()[row][0].character, 'A');
    assert_eq!(view.cells()[row][1].character, 'B');
    assert!(view
        .provenance
        .origin_spans
        .iter()
        .any(|span| span.raw_row == first));
    assert!(view
        .provenance
        .origin_spans
        .iter()
        .any(|span| span.raw_row == second));
    println!("FROST_NATIVE_MERGE source_ids={first:?},{second:?} row_sources={:?} spans={:?} frozen_cluster={:?}",view.provenance.row_sources,view.provenance.origin_spans,view.native_cluster_text(row,col));
    assert_eq!(view.native_cluster_text(row, col), Some("👩\u{200d}💻"));
    let selected = InlineTextSelection {
        highlight_revision: Some(view.view_revision()),
        viewport: view.as_ref().clone(),
        range: Selection {
            anchor: (row, col),
            active: (row, col + 1),
            mode: SelectionMode::Normal,
        },
        dragging: false,
    };
    assert_eq!(selected.copy().as_deref(), Some("👩\u{200d}💻"));
}

fn live_cluster() -> TerminalState {
    let mut t = TerminalState::new(8, 3);
    assert!(t.enable_native_grapheme_model());
    t.process_input("👩\u{200d}💻X".as_bytes());
    t
}
fn provenance_with(view: &ProjectedViewport, span: OriginSpan) -> ProjectedProvenance {
    ProjectedProvenance {
        origin_spans: vec![span],
        row_sources: view.provenance.row_sources.clone(),
    }
}
#[test]
fn native_freezer_rejects_out_of_bounds_and_wrong_source_hints() {
    let t = live_cluster();
    let mut t = t;
    let view = t.get_projected_viewport(true);
    let span = view.provenance.origin_spans[0];
    assert_eq!(view.native_cluster_text(0, 0), Some("👩\u{200d}💻"));
    let mut cases = Vec::new();
    let mut bad = span;
    bad.view_row = usize::MAX;
    cases.push(bad);
    let mut bad = span;
    bad.view_col_end = usize::MAX;
    cases.push(bad);
    let mut bad = span;
    bad.view_col_start = 2;
    bad.view_col_end = 1;
    cases.push(bad);
    let mut bad = span;
    bad.raw_col_start = usize::MAX;
    cases.push(bad);
    let mut bad = span;
    bad.raw_absolute_row = usize::MAX;
    cases.push(bad);
    let mut bad = span;
    bad.raw_row = t.raw_row_id_at_absolute(1).unwrap();
    cases.push(bad);
    for bad in cases {
        assert!(t
            .freeze_native_clusters(&provenance_with(&view, bad), view.row_view())
            .is_empty());
    }
}
#[test]
fn same_position_reorder_requires_stable_id_and_fresh_exact_source() {
    let mut t = live_cluster();
    let old = t.get_projected_viewport(true);
    let original_id = t.raw_row_id_at_absolute(0).unwrap();
    t.process_input(b"\x1b[1;1H\x1b[L");
    assert_ne!(t.raw_row_id_at_absolute(0), Some(original_id));
    assert_eq!(t.raw_row_id_at_absolute(1), Some(original_id));
    assert!(
        t.freeze_native_clusters(&old.provenance, old.row_view())
            .is_empty(),
        "old absolute hint must not read the replacement row"
    );
    let fresh = t.get_projected_viewport(true);
    assert_eq!(fresh.native_cluster_text(1, 0), Some("👩\u{200d}💻"));
    assert_eq!(fresh.native_cluster_text(0, 0), None);
    assert_eq!(
        old.native_cluster_text(0, 0),
        Some("👩\u{200d}💻"),
        "old immutable frame keeps its own original annotation"
    );
}
#[test]
fn runtime_unset_scalar_reflow_keeps_legacy_nfc_and_no_annotation() {
    let mut t = TerminalState::new(2, 2);
    t.process_input("ABe\u{301}X\r\n\r\n".as_bytes());
    assert!(!t.native_rich_enabled);
    t.on_resize(4, 2);
    t.scroll(2);
    let view = t.get_projected_viewport(true);
    assert!(!view.has_native_clusters());
    let row = view
        .cells()
        .iter()
        .position(|cells| cells[0].character == 'A')
        .unwrap();
    let selected = InlineTextSelection {
        highlight_revision: Some(view.view_revision()),
        viewport: view.as_ref().clone(),
        range: Selection {
            anchor: (row, 0),
            active: (row, 3),
            mode: SelectionMode::Normal,
        },
        dragging: false,
    };
    assert_eq!(selected.copy().as_deref(), Some("ABéX"));
}

#[test]
fn real_primary_pointer_selection_reads_lazy_merged_native_row() {
    let mut terminal = TerminalState::new(38, 16);
    assert!(terminal.enable_native_grapheme_model());
    let line = format!(
        "{}\x1b[48;2;19;83;127m👩\u{200d}💻\x1b[48;2;197;43;71mX\x1b[0m\r\n",
        "A".repeat(38)
    );
    terminal.process_input(line.as_bytes());
    terminal.process_input(b"FILLER\r\n".repeat(22).as_slice());
    terminal.scroll(30);
    assert!(terminal.scroll_offset > 0);
    terminal.on_resize(65, 16);
    assert!(!terminal.normalize_scrollback_width());
    let viewport = terminal.get_projected_viewport(true);
    let (row, column) = viewport
        .cells()
        .iter()
        .enumerate()
        .find_map(|(row, cells)| {
            cells
                .iter()
                .position(|cell| cell.character == '👩')
                .map(|column| (row, column))
        })
        .expect("the merged retained row remains visible");
    assert_eq!(
        viewport.native_cluster_text(row, column),
        Some("👩\u{200d}💻")
    );
    terminal.start_selection_in_projection(&viewport, (row, column), SelectionMode::Normal);
    terminal.update_selection_in_projection(&viewport, (row, column + 2));
    terminal.finish_inline_text_selection(true);
    let selected = terminal.copy_selection().unwrap();
    assert_eq!(selected, "👩\u{200d}💻X");
    assert_eq!(
        terminal.selection_clipboard_is_unsafe(&selected),
        !cfg!(feature = "native-grapheme-stable"),
        "lazy merged bytes require compiled-in clipboard certification"
    );
}

#[test]
fn physical_normalization_keeps_the_same_native_clipboard_bytes() {
    let mut terminal = TerminalState::new(38, 16);
    assert!(terminal.enable_native_grapheme_model());
    let line = format!("{}👩\u{200d}💻X\r\n", "A".repeat(38));
    terminal.process_input(line.as_bytes());
    terminal.process_input(b"FILLER\r\n".repeat(22).as_slice());
    terminal.on_resize(65, 16);
    assert_eq!(terminal.scroll_offset, 0);
    assert!(terminal.normalize_scrollback_width());
    terminal.scroll(30);
    let viewport = terminal.get_projected_viewport(true);
    let row = viewport
        .cells()
        .iter()
        .position(|cells| cells.get(38).is_some_and(|cell| cell.character == '👩'))
        .expect("the physically merged retained row remains visible");
    assert_eq!(viewport.native_cluster_text(row, 38), Some("👩\u{200d}💻"));
    terminal.start_selection_in_projection(&viewport, (row, 38), SelectionMode::Normal);
    terminal.update_selection_in_projection(&viewport, (row, 40));
    let selected = terminal.copy_selection().unwrap();
    assert_eq!(selected, "👩\u{200d}💻X");
    assert_eq!(
        terminal.selection_clipboard_is_unsafe(&selected),
        !cfg!(feature = "native-grapheme-stable"),
        "physically merged bytes require compiled-in clipboard certification"
    );
}

#[test]
fn explicit_row_growth_preserves_presentation_text_and_follows_the_new_width() {
    let mut terminal = TerminalState::new(8, 2);
    assert!(terminal.enable_native_grapheme_layout(NativeGraphemeLayout::InRowGrowth));
    terminal.process_input("✈".as_bytes());
    terminal.process_input("\u{fe0f}X".as_bytes());
    let view = terminal.get_projected_viewport(true);
    assert_eq!(view.native_cluster_text(0, 0), Some("✈\u{fe0f}"));
    assert!(view.cells()[0][1].flags.wide_continuation());
    assert_eq!(view.cells()[0][2].character, 'X');
    assert_eq!(terminal.vt.screen.cursor_col, 3);
    assert!(!terminal.enable_native_grapheme_model());

    let mut stable = TerminalState::new(8, 2);
    assert!(stable.enable_native_grapheme_model());
    stable.process_input("✈\u{fe0f}X".as_bytes());
    assert_eq!(stable.vt.screen.grid[0][1].character, 'X');
    assert_eq!(stable.vt.screen.cursor_col, 2);
}
