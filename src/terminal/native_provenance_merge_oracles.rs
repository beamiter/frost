//! A real production history->identity viewport merge, not a model of the freezer.
use super::*;
#[test]
fn identity_merge_keeps_second_source_row_original_cluster() {
    let mut t=TerminalState::new(2,2);assert!(t.enable_native_grapheme_model());
    t.process_input("AB👩\u{200d}💻\r\n\r\n".as_bytes());
    assert_eq!(t.scrollback.len(),2);assert!(t.scrollback[0].is_wrapped);
    let first=t.scrollback[0].raw_row_id();let second=t.scrollback[1].raw_row_id();
    assert_eq!(t.native_grapheme_copy_columns(1,0..2,64).unwrap(),"👩\u{200d}💻","core archive annotation is healthy before the product freezer");
    t.on_resize(4,2);t.scroll(2);
    let view=t.get_projected_viewport(true);
    let(row,col)=view.cells().iter().enumerate().find_map(|(r,cells)|cells.iter().position(|c|c.character=='👩').map(|c|(r,c))).expect("merged source row must actually be visible");
    assert_eq!(col,2);assert_eq!(view.cells()[row][0].character,'A');assert_eq!(view.cells()[row][1].character,'B');
    assert!(view.provenance.origin_spans.iter().any(|span|span.raw_row==first));
    assert!(view.provenance.origin_spans.iter().any(|span|span.raw_row==second));
    println!("FROST_NATIVE_MERGE source_ids={first:?},{second:?} row_sources={:?} spans={:?} frozen_cluster={:?}",view.provenance.row_sources,view.provenance.origin_spans,view.native_cluster_text(row,col));
    assert_eq!(view.native_cluster_text(row,col),Some("👩\u{200d}💻"));
    let selected=InlineTextSelection {viewport:view.as_ref().clone(),range:Selection{anchor:(row,col),active:(row,col+1),mode:SelectionMode::Normal},dragging:false};
    assert_eq!(selected.copy().as_deref(),Some("👩\u{200d}💻"));
}

fn live_cluster() -> TerminalState {
    let mut t=TerminalState::new(8,3);assert!(t.enable_native_grapheme_model());t.process_input("👩\u{200d}💻X".as_bytes());t
}
fn provenance_with(view: &ProjectedViewport, span: OriginSpan) -> ProjectedProvenance {
    ProjectedProvenance {origin_spans:vec![span],row_sources:view.provenance.row_sources.clone()}
}
#[test]
fn native_freezer_rejects_out_of_bounds_and_wrong_source_hints() {
    let t=live_cluster();let mut t=t;let view=t.get_projected_viewport(true);let span=view.provenance.origin_spans[0];
    assert_eq!(view.native_cluster_text(0,0),Some("👩\u{200d}💻"));
    let mut cases=Vec::new();
    let mut bad=span;bad.view_row=usize::MAX;cases.push(bad);
    let mut bad=span;bad.view_col_end=usize::MAX;cases.push(bad);
    let mut bad=span;bad.view_col_start=2;bad.view_col_end=1;cases.push(bad);
    let mut bad=span;bad.raw_col_start=usize::MAX;cases.push(bad);
    let mut bad=span;bad.raw_absolute_row=usize::MAX;cases.push(bad);
    let mut bad=span;bad.raw_row=t.raw_row_id_at_absolute(1).unwrap();cases.push(bad);
    for bad in cases {assert!(t.freeze_native_clusters(&provenance_with(&view,bad),view.row_view()).is_empty());}
}
#[test]
fn same_position_reorder_requires_stable_id_and_fresh_exact_source() {
    let mut t=live_cluster();let old=t.get_projected_viewport(true);let original_id=t.raw_row_id_at_absolute(0).unwrap();
    t.process_input(b"\x1b[1;1H\x1b[L");
    assert_ne!(t.raw_row_id_at_absolute(0),Some(original_id));assert_eq!(t.raw_row_id_at_absolute(1),Some(original_id));
    assert!(t.freeze_native_clusters(&old.provenance,old.row_view()).is_empty(),"old absolute hint must not read the replacement row");
    let fresh=t.get_projected_viewport(true);assert_eq!(fresh.native_cluster_text(1,0),Some("👩\u{200d}💻"));assert_eq!(fresh.native_cluster_text(0,0),None);
    assert_eq!(old.native_cluster_text(0,0),Some("👩\u{200d}💻"),"old immutable frame keeps its own original annotation");
}
#[test]
fn runtime_unset_scalar_reflow_keeps_legacy_nfc_and_no_annotation() {
    let mut t=TerminalState::new(2,2);t.process_input("ABe\u{301}X\r\n\r\n".as_bytes());assert!(!t.native_rich_enabled);
    t.on_resize(4,2);t.scroll(2);let view=t.get_projected_viewport(true);assert!(!view.has_native_clusters());
    let row=view.cells().iter().position(|cells|cells[0].character=='A').unwrap();
    let selected=InlineTextSelection {viewport:view.as_ref().clone(),range:Selection{anchor:(row,0),active:(row,3),mode:SelectionMode::Normal},dragging:false};
    assert_eq!(selected.copy().as_deref(),Some("ABéX"));
}
