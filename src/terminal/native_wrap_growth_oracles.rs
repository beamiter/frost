//! The initial physical-wrap capability certifies an ownerless native host.
//! Exact old profile boundaries and completed archive effects remain independent.
use super::*;
use jterm_engine::native_terminal::NativeTerminalHost;

fn wrap_terminal(cols: usize, rows: usize) -> TerminalState {
    let mut terminal = TerminalState::new(cols, rows);
    assert!(terminal.enable_native_grapheme_layout(NativeGraphemeLayout::ReversibleWrap));
    terminal
}
fn feed_partition(terminal: &mut TerminalState, text: &str, partition: usize) {
    match partition {
        0 => terminal.process_input(text.as_bytes()),
        1 => {
            for ch in text.chars() {
                terminal.process_input(ch.to_string().as_bytes());
            }
        }
        _ => {
            for byte in text.as_bytes() {
                terminal.process_input(&[*byte]);
            }
        }
    }
}
fn permit(terminal: &TerminalState) -> bool {
    let row = terminal
        .vt
        .screen
        .grid
        .raw_row_id(terminal.vt.screen.cursor_row)
        .unwrap();
    terminal.permits_frost_edge_growth(row)
}

#[test]
fn han_prefix_keeps_original_text_across_a_selector_and_wrap() {
    for partition in 0..3 {
        let mut terminal = wrap_terminal(8, 3);
        assert!(terminal.permits_grapheme_han_prefix());
        feed_partition(&mut terminal, "春夏秋冬", partition);
        feed_partition(&mut terminal, "\u{fe0f}九", partition);
        assert_eq!(
            terminal.native_grapheme_copy_columns(0, 0..8, 64).unwrap(),
            "春夏秋冬\u{fe0f}"
        );
        assert_eq!(terminal.vt.screen.grid[1][0].character, '九');
        assert_eq!(terminal.vt.screen.last_printed_char, Some('九'));
    }
}

#[test]
fn ascii_batch_stops_for_command_echo_and_resumes_for_command_output() {
    let mut terminal = wrap_terminal(40, 4);
    assert!(terminal.permits_grapheme_ascii_batch());
    assert!(terminal.permits_grapheme_han_prefix());
    terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07print hello");
    assert!(!terminal.permits_grapheme_ascii_batch());
    assert!(!terminal.permits_grapheme_han_prefix());
    terminal.process_input(b"\r\n\x1b]133;C\x07");
    assert!(terminal.permits_grapheme_ascii_batch());
    assert!(terminal.permits_grapheme_han_prefix());
    terminal.process_input(b"hello world 1");
    terminal.process_input("\u{fe0f}\u{20e3}".as_bytes());
    assert_eq!(
        terminal.native_grapheme_copy_columns(1, 0..14, 64).unwrap(),
        "hello world 1\u{fe0f}\u{20e3}"
    );
    terminal.process_input(b"\x1b]133;D;0\x07");
    assert_eq!(
        terminal.command_zones.back().unwrap().command.as_deref(),
        Some("print hello")
    );
}

#[test]
fn only_new_frozen_profile_certifies_ownerless_current_primary_row() {
    for profile in [
        NativeGraphemeLayout::StableWidth,
        NativeGraphemeLayout::InRowGrowth,
        NativeGraphemeLayout::ReversibleWidth,
    ] {
        let mut terminal = TerminalState::new(4, 2);
        assert!(terminal.enable_native_grapheme_layout(profile));
        assert!(!terminal.permits_grapheme_ascii_batch());
        assert!(!terminal.permits_grapheme_han_prefix());
        assert!(!permit(&terminal));
        assert!(!terminal.enable_native_grapheme_layout(NativeGraphemeLayout::ReversibleWrap));
        assert!(!permit(&terminal));
    }
    let mut terminal = wrap_terminal(4, 2);
    assert!(permit(&terminal));
    let other_row = terminal.vt.screen.grid.raw_row_id(1).unwrap();
    assert!(!terminal.permits_frost_edge_growth(other_row));
    for zone in [
        ZoneState::PromptStarted(0),
        ZoneState::CommandStarted(0, 0),
        ZoneState::OutputStarted(0, 0, 0),
    ] {
        terminal.current_zone_state = zone;
        assert!(!permit(&terminal));
    }
    terminal.current_zone_state = ZoneState::Idle;
    terminal.idle_background_output = Some(IdleBackgroundOutput::new(0, 0, 4));
    assert!(!permit(&terminal));
    terminal.idle_background_output = None;
    terminal.inline_cli_launch_floor = Some(0);
    assert!(!permit(&terminal));
    terminal.inline_cli_launch_floor = None;
    terminal.process_input(b"\x1b_Ga=T,f=32,s=1,v=1,i=41;AQIDBA==\x1b\\");
    assert!(!terminal.kitty_graphics.get_placements().is_empty());
    assert!(!permit(&terminal));
}

#[test]
fn unowned_last_column_growth_has_one_real_wrap_exact_copy_and_cpr() {
    for partition in 0..3 {
        let mut terminal = wrap_terminal(4, 2);
        feed_partition(&mut terminal, "ABC✈\u{fe0f}X", partition);
        assert_eq!(
            terminal.native_rich.as_ref().unwrap().report,
            Default::default()
        );
        assert!(terminal.scrollback.is_empty());
        assert_eq!(
            terminal.native_grapheme_copy_columns(0, 0..4, 64).unwrap(),
            "ABC"
        );
        assert_eq!(
            terminal.native_grapheme_copy_columns(1, 0..3, 64).unwrap(),
            "✈\u{fe0f}X"
        );
        assert_eq!(
            terminal.native_grapheme_copy_columns(1, 1..2, 64).unwrap(),
            ""
        );
        terminal.selection = Some(Selection {
            anchor: (0, 0),
            active: (1, 2),
            mode: SelectionMode::Normal,
        });
        assert_eq!(terminal.copy_selection().as_deref(), Some("ABC✈\u{fe0f}X"));
        assert!(!terminal.selection_clipboard_is_unsafe(&terminal.copy_selection().unwrap()));
        terminal.process_input(b"\x1b[6n");
        assert_eq!(terminal.output_buffer, b"\x1b[2;4R");
    }
}

#[test]
fn physical_growth_keeps_prior_scroll_and_archives_only_the_new_outgoing_row() {
    for partition in 0..3 {
        let mut terminal = wrap_terminal(4, 2);
        feed_partition(&mut terminal, "ABCDWXYZuvw✈", partition);
        assert_eq!(terminal.scrollback.len(), 1);
        let retained_id = terminal.scrollback[0].raw_row_id();
        let retained_cells = terminal.scrollback[0].decompress();
        let retained_wrap = terminal.scrollback[0].is_wrapped;
        let live_ids = terminal.vt.screen.grid.row_ids().to_vec();
        feed_partition(&mut terminal, "\u{fe0f}X", partition);
        assert_eq!(
            terminal.native_rich.as_ref().unwrap().report,
            Default::default()
        );
        assert_eq!(terminal.scrollback.len(), 2);
        assert_eq!(terminal.scrollback[0].raw_row_id(), retained_id);
        assert_eq!(terminal.scrollback[0].decompress(), retained_cells);
        assert_eq!(terminal.scrollback[0].is_wrapped, retained_wrap);
        assert_eq!(terminal.scrollback[1].raw_row_id(), live_ids[0]);
        assert_eq!(terminal.vt.screen.grid.raw_row_id(0), Some(live_ids[1]));
        assert!(!live_ids.contains(&terminal.vt.screen.grid.raw_row_id(1).unwrap()));
        for (row, text) in [(0, "ABCD"), (1, "WXYZ"), (2, "uvw"), (3, "✈\u{fe0f}X ")] {
            assert_eq!(
                terminal
                    .native_grapheme_copy_columns(row, 0..4, 64)
                    .unwrap(),
                text
            );
        }
        terminal.process_input(b"\x1b[6n");
        assert_eq!(terminal.output_buffer, b"\x1b[2;4R");
    }
}

#[test]
fn one_row_wrap_archives_the_restored_source_and_never_reuses_its_live_id() {
    for partition in 0..3 {
        let mut terminal = wrap_terminal(4, 1);
        let original = terminal.vt.screen.grid.raw_row_id(0).unwrap();
        feed_partition(&mut terminal, "ABC✈\u{fe0f}", partition);
        assert_eq!(
            terminal.native_rich.as_ref().unwrap().report,
            Default::default()
        );
        assert_eq!(terminal.scrollback.len(), 1);
        assert_eq!(terminal.scrollback[0].raw_row_id(), original);
        assert_ne!(terminal.vt.screen.grid.raw_row_id(0), Some(original));
        assert_eq!(
            terminal.native_grapheme_copy_columns(0, 0..4, 64).unwrap(),
            "ABC"
        );
        assert_eq!(
            terminal.native_grapheme_copy_columns(1, 0..2, 64).unwrap(),
            "✈\u{fe0f}"
        );
        terminal.process_input(b"\x1b[6n");
        assert_eq!(terminal.output_buffer, b"\x1b[1;3R");
    }
}

#[test]
fn prebase_provenance_refusal_cannot_be_bypassed_when_base_invalidates_its_owner() {
    let mut terminal = wrap_terminal(4, 2);
    terminal.process_input(b"ABC");
    let row = terminal.vt.screen.grid.raw_row_id(0).unwrap();
    terminal.finished_output_provenance.insert(
        41,
        FinishedOutputProvenance {
            range: FinishedOutputRange {
                zone_id: 41,
                start: RawCellBoundary { row, col: 3 },
                end: RawCellBoundary { row, col: 4 },
            },
            row_ids: vec![row],
        },
    );
    terminal.finished_output_owners.insert(
        row,
        vec![FinishedOutputOwner {
            zone_id: 41,
            start: 3,
            end: 4,
        }],
    );
    assert!(!permit(&terminal));
    terminal.process_input("✈".as_bytes());
    assert!(terminal.finished_output_provenance.is_empty());
    assert!(terminal.finished_output_owners.is_empty());
    let before = terminal.vt.screen.grid[0].to_vec();
    terminal.process_input("\u{fe0f}".as_bytes());
    assert_eq!(
        terminal
            .native_rich
            .as_ref()
            .unwrap()
            .report
            .needs_placement,
        1
    );
    assert_eq!(terminal.vt.screen.grid[0].to_vec(), before);
    assert!(terminal.scrollback.is_empty());
    assert_eq!(
        terminal.native_grapheme_copy_columns(0, 0..4, 64).unwrap(),
        "ABC✈"
    );
}

#[test]
fn occupied_destination_is_an_unchanged_proposal_not_an_undo_or_scalar_selector_write() {
    for neighbor in ["Q", " ", "界"] {
        let mut terminal = wrap_terminal(4, 2);
        terminal.process_input(format!("\x1b[2;2H{neighbor}\x1b[1;1HABC✈").as_bytes());
        let before: Vec<_> = (0..2)
            .map(|row| terminal.vt.screen.grid[row].to_vec())
            .collect();
        let ids = terminal.vt.screen.grid.row_ids().to_vec();
        terminal.process_input("\u{fe0f}".as_bytes());
        assert_eq!(
            terminal
                .native_rich
                .as_ref()
                .unwrap()
                .report
                .needs_placement,
            1
        );
        assert_eq!(
            (0..2)
                .map(|row| terminal.vt.screen.grid[row].to_vec())
                .collect::<Vec<_>>(),
            before
        );
        assert_eq!(terminal.vt.screen.grid.row_ids(), ids);
        assert!(terminal.scrollback.is_empty());
    }
}

#[test]
fn an_already_presented_narrow_source_is_dirtied_when_the_head_moves() {
    let mut terminal = wrap_terminal(4, 2);
    terminal.process_batch("ABC✈".as_bytes());
    let before = terminal.row_versions[0];
    let _presented = terminal.get_projected_viewport(true);
    terminal.process_batch("\u{fe0f}".as_bytes());
    assert_ne!(terminal.row_versions[0], before);
    assert_eq!(terminal.row_versions[0], terminal.grid_version);
    assert_eq!(terminal.row_versions[1], terminal.grid_version);
    assert_eq!(
        terminal.native_grapheme_copy_columns(0, 0..4, 64).unwrap(),
        "ABC"
    );
    assert_eq!(
        terminal.native_grapheme_copy_columns(1, 0..2, 64).unwrap(),
        "✈\u{fe0f}"
    );
}

#[test]
fn regional_indicator_original_bytes_survive_the_new_wrap_and_selection() {
    for partition in 0..3 {
        let mut terminal = wrap_terminal(4, 2);
        feed_partition(&mut terminal, "ABC🇺🇸X", partition);
        assert_eq!(
            terminal.native_rich.as_ref().unwrap().report,
            Default::default()
        );
        assert_eq!(
            terminal.native_grapheme_copy_columns(1, 0..3, 64).unwrap(),
            "🇺🇸X"
        );
        assert_eq!(
            terminal.native_grapheme_copy_columns(1, 1..2, 64).unwrap(),
            ""
        );
        terminal.selection = Some(Selection {
            anchor: (1, 0),
            active: (1, 2),
            mode: SelectionMode::Normal,
        });
        assert_eq!(terminal.copy_selection().as_deref(), Some("🇺🇸X"));
        assert!(!terminal.selection_clipboard_is_unsafe(&terminal.copy_selection().unwrap()));
    }
}

#[test]
fn normal_cross_seam_copy_uses_exact_live_retained_and_frozen_margin_proofs() {
    for archived in [false, true] {
        let mut terminal = wrap_terminal(4, 2);
        terminal.process_input(
            if archived {
                "ABC✈\u{fe0f}X\r\n\r\n"
            } else {
                "ABC✈\u{fe0f}X"
            }
            .as_bytes(),
        );
        terminal.selection = Some(Selection {
            anchor: (0, 0),
            active: (1, 2),
            mode: SelectionMode::Normal,
        });
        assert_eq!(terminal.copy_selection().as_deref(), Some("ABC✈\u{fe0f}X"));
        if archived {
            terminal.set_scroll_offset(terminal.scrollback.len());
        }
        let viewport = terminal.get_projected_viewport(true);
        let locate = |wanted| {
            viewport
                .cells()
                .iter()
                .enumerate()
                .find_map(|(row, cells)| {
                    cells
                        .iter()
                        .position(|cell| cell.character == wanted)
                        .map(|col| (row, col))
                })
                .unwrap()
        };
        let start = locate('A');
        let end = locate('X');
        terminal.clear_text_selection();
        terminal.start_selection_in_projection(&viewport, start, SelectionMode::Normal);
        terminal.update_selection_in_projection(&viewport, end);
        assert_eq!(terminal.copy_selection().as_deref(), Some("ABC✈\u{fe0f}X"));
        let plan = terminal.identity_projection_plan(4);
        let selection = TerminalState::new_projected_selection(
            &viewport,
            plan.plan_revision,
            TerminalState::projected_selection_point(&viewport, start).unwrap(),
            TerminalState::projected_selection_point(&viewport, end).unwrap(),
            SelectionMode::Normal,
        );
        assert_eq!(
            copy_projected_cells_with_clusters(
                &plan,
                &selection,
                &terminal.scrollback,
                &terminal.vt.screen.grid,
                true,
                true,
                None
            )
            .as_deref(),
            Some("ABC✈\u{fe0f}X")
        );
        assert!(terminal.start_snapshot_text_selection(&viewport, start, SelectionMode::Normal));
        terminal.update_inline_text_selection(end);
        assert_eq!(terminal.copy_selection().as_deref(), Some("ABC✈\u{fe0f}X"));
    }
}

#[test]
fn gap_copy_fix_keeps_last_row_rectangles_written_spaces_and_old_profiles_literal() {
    let mut terminal = wrap_terminal(4, 2);
    terminal.process_input("ABC✈\u{fe0f}X".as_bytes());
    terminal.selection = Some(Selection {
        anchor: (0, 0),
        active: (0, 3),
        mode: SelectionMode::Normal,
    });
    assert_eq!(terminal.copy_selection().as_deref(), Some("ABC "));
    terminal.selection.as_mut().unwrap().active = (1, 3);
    terminal.selection.as_mut().unwrap().mode = SelectionMode::Block;
    assert_eq!(
        terminal.copy_selection().as_deref(),
        Some("ABC \n✈\u{fe0f}X ")
    );
    for setup in [
        "\x1b[1;4H \x1b[1;1H",
        "\x1b[48;2;11;22;33m\x1b[1;4HQ\x1b[0m\x1b[1;1H",
    ] {
        let mut terminal = wrap_terminal(4, 2);
        terminal.process_input(format!("{setup}ABC✈\u{fe0f}X").as_bytes());
        assert_ne!(
            terminal.vt.screen.grid.wrap_margin(0),
            WrapMargin::SyntheticGap
        );
        terminal.selection = Some(Selection {
            anchor: (0, 0),
            active: (1, 2),
            mode: SelectionMode::Normal,
        });
        let expected = if setup.contains('Q') {
            "ABCQ✈\u{fe0f}X"
        } else {
            "ABC ✈\u{fe0f}X"
        };
        assert_eq!(terminal.copy_selection().as_deref(), Some(expected));
    }
    let mut legacy = TerminalState::new(4, 2);
    assert!(legacy.enable_native_grapheme_layout(NativeGraphemeLayout::StableWidth));
    legacy.process_input("ABC界X".as_bytes());
    legacy.selection = Some(Selection {
        anchor: (0, 0),
        active: (1, 2),
        mode: SelectionMode::Normal,
    });
    assert_eq!(legacy.copy_selection().as_deref(), Some("ABC 界X"));
}
