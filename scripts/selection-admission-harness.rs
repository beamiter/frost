//! Real production parser/planner/selection methods without the GUI test target.
#![allow(dead_code)]
pub(crate) use jterm_core::char_width;
#[path = "../src/ansi.rs"]
mod ansi;
#[path = "../src/block_hit_copy.rs"]
mod block_hit_copy;
#[path = "../src/block_mode.rs"]
mod block_mode;
#[path = "../src/block_numbers.rs"]
mod block_numbers;
#[path = "../src/block_query.rs"]
mod block_query;
#[path = "../src/chat_mode.rs"]
mod chat_mode;
#[path = "../src/config.rs"]
mod config;
#[path = "../src/debug.rs"]
mod debug;
#[path = "../src/delimited_reference.rs"]
mod delimited_reference;
#[path = "../src/fold_preview.rs"]
mod fold_preview;
#[path = "../src/glass_layout.rs"]
mod glass_layout;
#[path = "../src/glass_shell_tokens.rs"]
mod glass_shell_tokens;
#[path = "../src/immersive_command.rs"]
mod immersive_command;
#[path = "../src/kitty_graphics.rs"]
mod kitty_graphics;
#[path = "../src/link.rs"]
mod link;
#[path = "../src/organism.rs"]
mod organism;
#[path = "../src/organism_activity.rs"]
mod organism_activity;
#[path = "../src/organism_preview.rs"]
mod organism_preview;
#[path = "../src/organism_wake_plan.rs"]
mod organism_wake_plan;
#[path = "../src/organism_watch.rs"]
mod organism_watch;
#[path = "../src/persistence.rs"]
mod persistence;
#[path = "../src/relative_scroll_admission.rs"]
mod relative_scroll_admission;
#[path = "../src/review_text.rs"]
mod review_text;
#[path = "../src/search.rs"]
mod search;
#[path = "../src/search_replace.rs"]
mod search_replace;
mod terminal;
#[path = "../vendor/welcome_scene.rs"]
mod welcome_scene;
use terminal::{ProjectionPolicy, ProjectionViewState, SelectionMode, TerminalState};

fn main() {
    for bubbles in [false, true] {
        let mut terminal = TerminalState::new(80, 24);
        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07echo hello\r\n\x1b]133;C\x07hello world\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07draft");
        let mut policy = ProjectionPolicy::new();
        policy.set_chat(true);
        policy.set_native_chrome(false, 3);
        policy.set_command_bubbles(bubbles);
        let mut state = ProjectionViewState::new();
        let view = terminal.get_projected_viewport_with_state(true, &policy, &mut state);
        for (needle, expected) in [
            ("$ echo hello", "echo"),
            ("hello world", "hello"),
            ("$ draft", "draft"),
        ] {
            let (row, col) = view
                .cells()
                .iter()
                .enumerate()
                .find_map(|(row, cells)| {
                    let text: String = cells.iter().map(|cell| cell.character).collect();
                    text.find(needle)
                        .map(|start| (row, start + needle.find(expected).unwrap()))
                })
                .expect("real command, output and draft must be visible");
            terminal.start_selection_in_projection(&view, (row, col), SelectionMode::Normal);
            terminal.update_selection_in_projection(&view, (row, col + expected.len() - 1));
            assert_eq!(
                terminal.copy_selection().as_deref(),
                Some(expected),
                "drag, bubbles={bubbles}"
            );
            terminal.select_word_in_projection(&view, row, col + 1);
            assert_eq!(
                terminal.copy_selection().as_deref(),
                Some(expected),
                "word, bubbles={bubbles}"
            );
            terminal.select_line_in_projection(&view, row);
            assert!(
                terminal.copy_selection().unwrap().contains(needle),
                "line, bubbles={bubbles}"
            );
        }
        terminal.process_input(b"\x1b[?1049h");
        terminal.update_selection_in_projection(&view, (0, 0));
        assert!(
            terminal.copy_selection().is_none(),
            "stale source must remain rejected"
        );
    }
    println!("PASS: real parser, Block/Chat layouts, command/output/draft drag/word/line selection and stale-source rejection");

    let mut terminal = TerminalState::new(40, 8);
    terminal.process_batch("\x1b[?1049h\x1b[?1002;1006h界A\r\n界B".as_bytes());
    let published = terminal.get_projected_viewport(true);
    assert!(terminal.application_owns_pointer());
    assert!(terminal.start_cli_text_selection(&published, (0, 1), SelectionMode::Block));
    terminal.process_batch(b"\x1b[?2026h\x1b[2J\x1b[Hreplacement");
    terminal.update_inline_text_selection((1, 2));
    assert_eq!(
        terminal.row_selection_cols_in_projection(&published, 0),
        Some((0, 2))
    );
    terminal.finish_inline_text_selection(true);
    terminal.process_batch(b"\x1b[?2026l");
    assert_eq!(terminal.copy_selection().as_deref(), Some("界A\n界B"));
    let changed = terminal.get_projected_viewport(true);
    assert_eq!(terminal.row_selection_cols_in_projection(&changed, 0), None);
    assert!(terminal.start_cli_text_selection(&changed, (0, 0), SelectionMode::Normal));
    terminal.update_inline_text_selection((0, 4));
    terminal.finish_inline_text_selection(true);
    terminal.process_batch(b"\x1b[?2026h\x1b[6;1Hstatus update\x1b[?2026l");
    let repainted = terminal.get_projected_viewport(true);
    assert_ne!(changed.view_revision(), repainted.view_revision());
    assert_eq!(
        terminal.row_selection_cols_in_projection(&repainted, 0),
        Some((0, 4))
    );
    terminal.process_batch(b"\x1b[?2026h\x1b[?1002l\x1b[1;1H\x1b[31mrepla\x1b[0m\x1b[1;30H*");
    assert!(!terminal.projection_interaction_allowed(&repainted));
    assert_eq!(
        terminal.row_selection_cols_in_projection(&repainted, 0),
        Some((0, 4))
    );
    terminal.process_batch(b"\x1b[?1002h\x1b[?2026l");
    let styled = terminal.get_projected_viewport(true);
    assert!(
        !styled.same_alternate_row(&repainted, 0),
        "click must still be revalidated"
    );
    assert_eq!(
        terminal.row_selection_cols_in_projection(&styled, 0),
        Some((0, 4))
    );
    for text in [b"other", b"repla"] {
        terminal.process_batch(b"\x1b[1;1H");
        terminal.process_batch(text);
        let frame = terminal.get_projected_viewport(true);
        assert_eq!(terminal.row_selection_cols_in_projection(&frame, 0), None);
        assert_eq!(terminal.copy_selection().as_deref(), Some("repla"));
    }
    let frame = terminal.get_projected_viewport(true);
    terminal.select_word_in_projection(&frame, 0, 2);
    let word = terminal
        .row_selection_cols_in_projection(&frame, 0)
        .unwrap();
    terminal.process_batch(b"\x1b[?2026h\x1b[6;1Hnext update");
    assert!(!terminal.projection_interaction_allowed(&frame));
    assert_eq!(
        terminal.row_selection_cols_in_projection(&frame, 0),
        Some(word)
    );
    terminal.process_batch(b"\x1b[?2026l");
    terminal.process_batch(b"\x1b[?1049l");
    assert!(terminal.copy_selection().is_none());
    assert!(!terminal.start_cli_text_selection(&published, (0, 0), SelectionMode::Normal));
    println!(
        "PASS: fullscreen CLI retains wide-cell selections across redraws and retires them on exit"
    );
}
