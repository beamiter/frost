//! Actual selection provenance, never a global invisible-character allowance.
use super::*;
fn selected(archived: bool, mode: SelectionMode) -> TerminalState {
    let mut t = TerminalState::new(12, 2);
    assert!(t.enable_native_grapheme_model());
    t.process_input(
        if archived {
            "👩\u{200d}💻X\r\n\r\n"
        } else {
            "👩\u{200d}💻X"
        }
        .as_bytes(),
    );
    t.selection = Some(Selection {
        anchor: (0, 0),
        active: (0, 2),
        mode,
    });
    t
}
#[test]
fn only_complete_unicode_emoji_joiner_contractions_are_certified() {
    for (text, count) in [
        ("👩\u{200d}💻", 1),
        ("👩🏽\u{200d}💻", 1),
        ("👨\u{200d}👩\u{200d}👦", 2),
    ] {
        assert_eq!(certified_emoji_joiners(text), count, "{text}");
    }
    for text in [
        "a\u{200d}b",
        "a\u{200d}",
        "中\u{200d}中",
        "\u{200d}👩",
        "👩\u{200d}",
        "👩\u{200d}\u{200d}💻",
        "👩\u{200d}a",
        "👩\u{200d}💻\u{202e}",
        "👩\u{200d}💻\u{fe0f}",
    ] {
        assert_eq!(certified_emoji_joiners(text), 0, "{text}");
    }
}
#[test]
fn actual_live_and_retained_selection_authorizes_only_its_annotated_output() {
    for archived in [false, true] {
        for mode in [SelectionMode::Normal, SelectionMode::Block] {
            let t = selected(archived, mode);
            let text = t.copy_selection().unwrap();
            assert_eq!(text, "👩\u{200d}💻X");
            assert!(
                crate::block_mode::clipboard_multiline_is_unsafe(&text),
                "global/external policy remains strict"
            );
            assert!(!t.selection_clipboard_is_unsafe(&text));
            assert!(
                t.selection_clipboard_is_unsafe("👩\u{200d}💻"),
                "external substring is not the copied selection"
            );
            assert!(t.selection_clipboard_is_unsafe("👩\u{200d}💻X\u{200d}"));
        }
    }
    let legacy = TerminalState::new(12, 2);
    assert!(legacy.selection_clipboard_is_unsafe("👩\u{200d}💻"));
}
#[test]
fn frozen_inline_annotation_survives_overwrite_without_blessing_new_source() {
    let mut t = selected(false, SelectionMode::Normal);
    let view = t.get_projected_viewport(true);
    t.selection = None;
    t.inline_text_selection = Some(InlineTextSelection {
        highlight_revision: Some(view.view_revision()),
        viewport: view.as_ref().clone(),
        range: Selection {
            anchor: (0, 0),
            active: (0, 2),
            mode: SelectionMode::Normal,
        },
        dragging: false,
    });
    t.process_input(b"\rREPLACED");
    let text = t.copy_selection().unwrap();
    assert_eq!(text, "👩\u{200d}💻X");
    assert!(!t.selection_clipboard_is_unsafe(&text));
    t.clear_text_selection();
    assert!(t.selection_clipboard_is_unsafe(&text));
}
#[test]
fn unbound_or_unselected_joiners_and_other_invisibles_never_gain_credit() {
    let mut t = selected(false, SelectionMode::Normal);
    // A distinct row keeps the valid row's annotation alive. IndexMut on
    // the annotated row intentionally retires all its annotations.
    t.vt.screen.grid[1][0].character = '\u{200d}';
    t.selection.as_mut().unwrap().active = (1, 0);
    let text = t.copy_selection().unwrap();
    assert!(text.starts_with("👩\u{200d}💻X"));
    assert_eq!(text.chars().filter(|c| *c == '\u{200d}').count(), 2);
    assert!(
        t.selection_clipboard_is_unsafe(&text),
        "certified head cannot pay for an unrelated joiner"
    );
    t.selection.as_mut().unwrap().anchor = (1, 0);
    let text = t.copy_selection().unwrap();
    assert_eq!(text, "\u{200d}");
    assert!(
        t.selection_clipboard_is_unsafe(&text),
        "unselected annotation cannot pay for a selected scalar joiner"
    );
    for bad in [
        '\u{200b}', '\u{200c}', '\u{202e}', '\u{2066}', '\u{fe0f}', '\x1b', '\0',
    ] {
        t.vt.screen.grid[1][0].character = bad;
        t.selection.as_mut().unwrap().anchor = (0, 0);
        let text = t.copy_selection().unwrap();
        assert!(text.starts_with("👩\u{200d}💻X"));
        assert!(
            t.selection_clipboard_is_unsafe(&text),
            "other scalar must keep old refusal: {bad:?}"
        );
    }
}

#[test]
fn selected_in_row_emoji_presentation_round_trips_only_its_own_selector() {
    assert!(!certified_emoji_presentation("a\u{fe0f}"));
    assert!(!certified_emoji_presentation("\u{fe0f}"));

    for grapheme in ["✈\u{fe0f}", "#\u{fe0f}"] {
        let mut terminal = TerminalState::new(12, 2);
        assert!(terminal.enable_native_grapheme_layout(NativeGraphemeLayout::InRowGrowth));
        let original = format!("{grapheme}X");
        terminal.process_input(original.as_bytes());
        terminal.selection = Some(Selection {
            anchor: (0, 0),
            active: (0, 2),
            mode: SelectionMode::Normal,
        });
        let visible = terminal.copy_selection().unwrap();
        assert_eq!(visible, original);
        assert!(crate::block_mode::clipboard_multiline_is_unsafe(&visible));
        assert!(!terminal.selection_clipboard_is_unsafe(&visible));

        terminal.vt.screen.grid[1][0].character = '\u{fe0f}';
        terminal.selection.as_mut().unwrap().active = (1, 0);
        let with_unbound_selector = terminal.copy_selection().unwrap();
        assert_eq!(
            with_unbound_selector
                .chars()
                .filter(|c| *c == '\u{fe0f}')
                .count(),
            2
        );
        assert!(terminal.selection_clipboard_is_unsafe(&with_unbound_selector));
    }
}

fn selected_growth(archived: bool, mode: SelectionMode) -> TerminalState {
    let mut terminal = TerminalState::new(12, 2);
    assert!(terminal.enable_native_grapheme_layout(NativeGraphemeLayout::InRowGrowth));
    terminal.process_input(
        if archived {
            "✈\u{fe0f}X\r\n\r\n"
        } else {
            "✈\u{fe0f}X"
        }
        .as_bytes(),
    );
    terminal.selection = Some(Selection {
        anchor: (0, 0),
        active: (0, 2),
        mode,
    });
    terminal
}

#[test]
fn growth_selection_certifies_its_own_live_and_retained_emoji_selector() {
    for archived in [false, true] {
        for mode in [SelectionMode::Normal, SelectionMode::Block] {
            let terminal = selected_growth(archived, mode);
            let text = terminal.copy_selection().unwrap();
            assert_eq!(text, "✈\u{fe0f}X");
            assert!(crate::block_mode::clipboard_multiline_is_unsafe(&text));
            assert!(!terminal.selection_clipboard_is_unsafe(&text));
            assert!(terminal.selection_clipboard_is_unsafe("✈\u{fe0f}"));
        }
    }
}

#[test]
fn growth_selector_credit_cannot_pay_for_unattached_selectors_or_other_controls() {
    let mut terminal = selected_growth(false, SelectionMode::Normal);
    terminal.selection.as_mut().unwrap().active = (1, 0);
    for character in [
        '\u{fe0f}', '\u{fe0e}', '\u{202e}', '\u{2066}', '\u{200d}', '\x1b',
    ] {
        terminal.vt.screen.grid[1][0].character = character;
        let text = terminal.copy_selection().unwrap();
        assert!(text.starts_with("✈\u{fe0f}X"));
        assert!(
            terminal.selection_clipboard_is_unsafe(&text),
            "{character:?}"
        );
    }
    terminal.vt.screen.grid[1][0].character = '\u{fe0f}';
    terminal.selection.as_mut().unwrap().anchor = (1, 0);
    assert!(terminal.selection_clipboard_is_unsafe(&terminal.copy_selection().unwrap()));
}

#[test]
fn identical_selector_text_without_annotation_or_growth_policy_stays_refused() {
    let mut terminal = selected_growth(false, SelectionMode::Normal);
    let text = terminal.copy_selection().unwrap();
    terminal.native_rich.as_mut().unwrap().layout = NativeGraphemeLayout::StableWidth;
    assert!(terminal.selection_clipboard_is_unsafe(&text));
    terminal.native_rich.as_mut().unwrap().layout = NativeGraphemeLayout::InRowGrowth;
    // A scalar row replacement retires its annotations even if its visible
    // scalars reconstruct the identical candidate clipboard string.
    let row = &mut terminal.vt.screen.grid[0];
    for (cell, character) in row.iter_mut().zip(['✈', '\u{fe0f}', 'X']) {
        *cell = TerminalCell::default();
        cell.character = character;
    }
    assert_eq!(terminal.copy_selection().as_deref(), Some(text.as_str()));
    assert!(terminal.selection_clipboard_is_unsafe(&text));
}

#[test]
fn only_real_emoji_text_presentation_contraction_certifies_vs15() {
    for text in ["☕\u{fe0e}", "⌚\u{fe0e}"] {
        assert!(certified_text_presentation(text), "{text}");
    }
    for text in [
        "\u{fe0e}",
        "a\u{fe0e}",
        "界\u{fe0e}",
        "✈\u{fe0e}",
        "☕\u{fe0f}",
        "☕\u{fe0e}\u{fe0e}",
        "☕\u{fe0e}\u{202e}",
    ] {
        assert!(!certified_text_presentation(text), "{text}");
    }
}

fn selected_reversible(archived: bool, mode: SelectionMode) -> TerminalState {
    let mut terminal = TerminalState::new(12, 2);
    assert!(terminal.enable_native_grapheme_layout(NativeGraphemeLayout::ReversibleWidth));
    terminal.process_input(
        if archived {
            "☕\u{fe0e}✈\u{fe0f}X\r\n\r\n"
        } else {
            "☕\u{fe0e}✈\u{fe0f}X"
        }
        .as_bytes(),
    );
    terminal.selection = Some(Selection {
        anchor: (0, 0),
        active: (0, 3),
        mode,
    });
    terminal
}

#[test]
fn reversible_selection_certifies_both_selectors_only_from_its_live_or_retained_heads() {
    for archived in [false, true] {
        for mode in [SelectionMode::Normal, SelectionMode::Block] {
            let mut terminal = selected_reversible(archived, mode);
            let text = terminal.copy_selection().unwrap();
            assert_eq!(text, "☕\u{fe0e}✈\u{fe0f}X");
            assert!(crate::block_mode::clipboard_multiline_is_unsafe(&text));
            assert!(!terminal.selection_clipboard_is_unsafe(&text));
            assert!(terminal.selection_clipboard_is_unsafe("☕\u{fe0e}"));
            for profile in [
                NativeGraphemeLayout::StableWidth,
                NativeGraphemeLayout::InRowGrowth,
            ] {
                terminal.native_rich.as_mut().unwrap().layout = profile;
                assert!(terminal.selection_clipboard_is_unsafe(&text));
            }
        }
    }
}

#[test]
fn reversible_selector_credit_cannot_pay_for_unattached_or_unapproved_text() {
    let mut terminal = selected_reversible(false, SelectionMode::Normal);
    terminal.selection.as_mut().unwrap().active = (1, 0);
    for character in [
        '\u{fe0e}', '\u{fe0f}', '\u{202e}', '\u{2066}', '\u{200d}', '\x1b',
    ] {
        terminal.vt.screen.grid[1][0].character = character;
        let text = terminal.copy_selection().unwrap();
        assert!(text.starts_with("☕\u{fe0e}✈\u{fe0f}X"));
        assert!(
            terminal.selection_clipboard_is_unsafe(&text),
            "{character:?}"
        );
    }
    // Identical bytes reconstructed from scalars have no annotation provenance.
    terminal.selection.as_mut().unwrap().active = (0, 4);
    let row = &mut terminal.vt.screen.grid[0];
    for (cell, character) in row.iter_mut().zip(['☕', '\u{fe0e}', '✈', '\u{fe0f}', 'X']) {
        *cell = TerminalCell::default();
        cell.character = character;
    }
    let text = terminal.copy_selection().unwrap();
    assert_eq!(text, "☕\u{fe0e}✈\u{fe0f}X");
    assert!(terminal.selection_clipboard_is_unsafe(&text));
}

#[test]
fn wrap_profile_uses_only_current_selected_annotation_selector_credit() {
    for archived in [false, true] {
        for mode in [SelectionMode::Normal, SelectionMode::Block] {
            let mut terminal = TerminalState::new(8, 2);
            assert!(terminal.enable_native_grapheme_layout(NativeGraphemeLayout::ReversibleWrap));
            terminal.process_input(
                if archived {
                    "☕\u{fe0e}✈\u{fe0f}X\r\n\r\n"
                } else {
                    "☕\u{fe0e}✈\u{fe0f}X"
                }
                .as_bytes(),
            );
            terminal.selection = Some(Selection {
                anchor: (0, 0),
                active: (0, 3),
                mode,
            });
            let text = terminal.copy_selection().unwrap();
            assert_eq!(text, "☕\u{fe0e}✈\u{fe0f}X");
            assert!(crate::block_mode::clipboard_multiline_is_unsafe(&text));
            assert!(!terminal.selection_clipboard_is_unsafe(&text));
            assert!(terminal.selection_clipboard_is_unsafe("☕\u{fe0e}"));
        }
    }
    let mut terminal = TerminalState::new(8, 2);
    assert!(terminal.enable_native_grapheme_layout(NativeGraphemeLayout::ReversibleWrap));
    terminal.process_input("✈\u{fe0f}X".as_bytes());
    terminal.selection = Some(Selection {
        anchor: (0, 0),
        active: (1, 0),
        mode: SelectionMode::Normal,
    });
    for bad in ['\u{fe0e}', '\u{fe0f}', '\u{202e}', '\u{200d}'] {
        terminal.vt.screen.grid[1][0].character = bad;
        assert!(terminal.selection_clipboard_is_unsafe(&terminal.copy_selection().unwrap()));
    }
}

#[test]
fn wrap_keycap_credit_requires_the_complete_independently_valid_shape() {
    for base in "0123456789#*".chars() {
        assert_eq!(
            certified_wrap_keycap_selector(&format!("{base}\u{fe0f}\u{20e3}")),
            1
        );
    }
    for text in [
        "\u{fe0f}\u{20e3}",
        "a\u{fe0f}\u{20e3}",
        "1\u{fe0e}\u{20e3}",
        "1\u{fe0f}",
        "1\u{fe0f}\u{20e3}\u{fe0f}",
        "1\u{fe0f}\u{20e3}\u{202e}",
    ] {
        assert_eq!(certified_wrap_keycap_selector(text), 0, "{text}");
    }
}

#[test]
fn only_wrap_profile_selected_live_or_retained_keycaps_can_pay_for_vs16() {
    for base in "0123456789#*".chars() {
        for archived in [false, true] {
            for mode in [SelectionMode::Normal, SelectionMode::Block] {
                let text = format!("{base}\u{fe0f}\u{20e3}X");
                let mut terminal = TerminalState::new(8, 2);
                assert!(
                    terminal.enable_native_grapheme_layout(NativeGraphemeLayout::ReversibleWrap)
                );
                terminal.process_input(
                    format!("{text}{}", if archived { "\r\n\r\n" } else { "" }).as_bytes(),
                );
                terminal.selection = Some(Selection {
                    anchor: (0, 0),
                    active: (0, 2),
                    mode,
                });
                assert_eq!(terminal.copy_selection().as_deref(), Some(text.as_str()));
                assert!(!terminal.selection_clipboard_is_unsafe(&text));
                assert!(crate::block_mode::clipboard_multiline_is_unsafe(&text));
                terminal.native_rich.as_mut().unwrap().layout = NativeGraphemeLayout::InRowGrowth;
                assert!(
                    terminal.selection_clipboard_is_unsafe(&text),
                    "old profile gains no new credit"
                );
            }
        }
    }
}

#[test]
fn unannotated_keycap_and_extra_selector_or_bidi_text_remain_unsafe() {
    let mut terminal = TerminalState::new(8, 2);
    assert!(terminal.enable_native_grapheme_layout(NativeGraphemeLayout::ReversibleWrap));
    let text = "1\u{fe0f}\u{20e3}X";
    terminal.process_input(text.as_bytes());
    terminal.selection = Some(Selection {
        anchor: (0, 0),
        active: (1, 0),
        mode: SelectionMode::Normal,
    });
    for bad in ['\u{fe0f}', '\u{202e}', '\u{200d}'] {
        terminal.vt.screen.grid[1][0].character = bad;
        assert!(terminal.selection_clipboard_is_unsafe(&terminal.copy_selection().unwrap()));
    }
    for (cell, character) in terminal.vt.screen.grid[0].iter_mut().zip(text.chars()) {
        *cell = TerminalCell::default();
        cell.character = character;
    }
    terminal.selection.as_mut().unwrap().active = (0, 3);
    assert_eq!(terminal.copy_selection().as_deref(), Some(text));
    assert!(terminal.selection_clipboard_is_unsafe(text));
}
