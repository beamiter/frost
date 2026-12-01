//! Actual selection provenance, never a global invisible-character allowance.
use super::*;
fn selected(archived: bool, mode: SelectionMode) -> TerminalState {
    let mut t=TerminalState::new(12,2);assert!(t.enable_native_grapheme_model());
    t.process_input(if archived { "👩\u{200d}💻X\r\n\r\n" }else{"👩\u{200d}💻X"}.as_bytes());
    t.selection=Some(Selection {anchor:(0,0),active:(0,2),mode});t
}
#[test]
fn only_complete_unicode_emoji_joiner_contractions_are_certified() {
    for (text,count) in [("👩\u{200d}💻",1),("👩🏽\u{200d}💻",1),("👨\u{200d}👩\u{200d}👦",2)] {assert_eq!(certified_emoji_joiners(text),count,"{text}");}
    for text in ["a\u{200d}b","a\u{200d}","中\u{200d}中","\u{200d}👩","👩\u{200d}","👩\u{200d}\u{200d}💻","👩\u{200d}a","👩\u{200d}💻\u{202e}","👩\u{200d}💻\u{fe0f}"] {assert_eq!(certified_emoji_joiners(text),0,"{text}");}
}
#[test]
fn actual_live_and_retained_selection_authorizes_only_its_annotated_output() {
    for archived in [false,true] {for mode in [SelectionMode::Normal,SelectionMode::Block] {
        let t=selected(archived,mode);let text=t.copy_selection().unwrap();assert_eq!(text,"👩\u{200d}💻X");
        assert!(crate::block_mode::clipboard_multiline_is_unsafe(&text),"global/external policy remains strict");
        assert!(!t.selection_clipboard_is_unsafe(&text));
        assert!(t.selection_clipboard_is_unsafe("👩\u{200d}💻"),"external substring is not the copied selection");
        assert!(t.selection_clipboard_is_unsafe("👩\u{200d}💻X\u{200d}"));
    }}
    let legacy=TerminalState::new(12,2);assert!(legacy.selection_clipboard_is_unsafe("👩\u{200d}💻"));
}
#[test]
fn frozen_inline_annotation_survives_overwrite_without_blessing_new_source() {
    let mut t=selected(false,SelectionMode::Normal);let view=t.get_projected_viewport(true);
    t.selection=None;t.inline_text_selection=Some(InlineTextSelection { viewport:view.as_ref().clone(),range:Selection {anchor:(0,0),active:(0,2),mode:SelectionMode::Normal},dragging:false });
    t.process_input(b"\rREPLACED");let text=t.copy_selection().unwrap();assert_eq!(text,"👩\u{200d}💻X");assert!(!t.selection_clipboard_is_unsafe(&text));
    t.clear_text_selection();assert!(t.selection_clipboard_is_unsafe(&text));
}
#[test]
fn unbound_or_unselected_joiners_and_other_invisibles_never_gain_credit() {
    let mut t=selected(false,SelectionMode::Normal);
    // A distinct row keeps the valid row's annotation alive. IndexMut on
    // the annotated row intentionally retires all its annotations.
    t.vt.screen.grid[1][0].character='\u{200d}';t.selection.as_mut().unwrap().active=(1,0);
    let text=t.copy_selection().unwrap();assert!(text.starts_with("👩\u{200d}💻X"));assert_eq!(text.chars().filter(|c|*c=='\u{200d}').count(),2);assert!(t.selection_clipboard_is_unsafe(&text),"certified head cannot pay for an unrelated joiner");
    t.selection.as_mut().unwrap().anchor=(1,0);let text=t.copy_selection().unwrap();assert_eq!(text,"\u{200d}");assert!(t.selection_clipboard_is_unsafe(&text),"unselected annotation cannot pay for a selected scalar joiner");
    for bad in ['\u{200b}','\u{200c}','\u{202e}','\u{2066}','\u{fe0f}','\x1b','\0'] {
        t.vt.screen.grid[1][0].character=bad;t.selection.as_mut().unwrap().anchor=(0,0);let text=t.copy_selection().unwrap();assert!(text.starts_with("👩\u{200d}💻X"));assert!(t.selection_clipboard_is_unsafe(&text),"other scalar must keep old refusal: {bad:?}");
    }
}
