//! Explicit production Frost model/archive route, no renderer or UI selection.
use super::*;
use std::time::{Duration, Instant};
const FIXTURES: [(&str, &str, usize); 3] = [
    ("combining", "e\u{301}", 1),
    ("zwj", "👩\u{200d}💻", 2),
    ("skin", "👍🏽", 2),
];
fn verify(text: &str, width: usize, bytes: &[u8], partition: usize) -> TerminalState {
    let mut t = TerminalState::new(8, 2);
    assert!(t.enable_native_grapheme_model());
    let parts: Vec<&[u8]> = match partition {
        0 => vec![bytes],
        1 => std::str::from_utf8(bytes)
            .unwrap()
            .char_indices()
            .map(|(i, c)| &bytes[i..i + c.len_utf8()])
            .collect(),
        _ => bytes.chunks(1).collect(),
    };
    for b in parts {
        t.process_input(b);
    }
    assert_eq!(t.native_rich.as_ref().unwrap().report, Default::default());
    assert!(!t.scrollback.is_empty());
    assert_eq!(
        t.native_grapheme_copy_columns(0, 0..width + 1, 64).unwrap(),
        format!("{text}X")
    );
    t.selection = Some(Selection {
        anchor: (0, 0),
        active: (0, width),
        mode: SelectionMode::Normal,
    });
    assert_eq!(
        t.copy_selection().as_deref(),
        Some(format!("{text}X").as_str())
    );
    #[cfg(feature = "native-grapheme-stable")]
    assert!(!t.selection_clipboard_is_unsafe(&t.copy_selection().unwrap()));
    t.selection = Some(Selection {
        anchor: (0, 0),
        active: (0, width - 1),
        mode: SelectionMode::Block,
    });
    assert_eq!(t.copy_selection().as_deref(), Some(text));
    if width == 2 {
        assert_eq!(t.native_grapheme_copy_columns(0, 1..2, 64).unwrap(), "");
    }
    assert!(t.scrollback[0].raw_row_id().is_tracked());
    t
}
#[test]
fn model_stable_original_utf8_archive_and_scalar_compatibility() {
    for (_, text, width) in FIXTURES {
        for p in 0..3 {
            let bytes = format!("{text}X\r\n\r\n").into_bytes();
            let mut t = verify(text, width, &bytes, p);
            assert!(t.scrollback.retained_bytes() > 0);
            t.scrollback.clear();
            assert_eq!(t.scrollback.retained_bytes(), 0);
        }
    }
    let mut legacy = TerminalState::new(8, 2);
    legacy.process_input("e\u{301}X\r\n\r\n".as_bytes());
    assert!(!legacy.native_rich_enabled);
    assert_eq!(legacy.scrollback[0].decompress()[0].character, 'é');
    assert_eq!(
        jterm_engine::native_rich_text::NativeRichRow::retained_cluster(&legacy.scrollback[0], 0),
        None
    );
    assert!(!legacy.enable_native_grapheme_model());
}
#[test]
fn real_product_pty_stable_original_utf8_archive_copy() {
    let root = std::env::temp_dir().join(format!("frost-p06-rich-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let script = root.join("producer.py");
    std::fs::write(&script,"import os,sys,tty,time\nassert os.isatty(0) and os.isatty(1)\ntty.setraw(0)\nb=sys.argv[1].encode()+b'X\\r\\n\\r\\n'\nmode=int(sys.argv[2])\np=[b] if mode==0 else ([c.encode() for c in b.decode()] if mode==1 else [bytes([x]) for x in b])\nfor x in p: os.write(1,x);time.sleep(.001)\n").unwrap();
    for (name, text, width) in FIXTURES {
        for partition in 0..3 {
            let argv = vec![
                "/usr/bin/python3".into(),
                script.to_string_lossy().into_owned(),
                text.into(),
                partition.to_string(),
            ];
            let mut pty = crate::pty::Pty::new_with_cwd_env(
                8,
                2,
                root.to_str(),
                None,
                None,
                Some(&argv),
                &[
                    ("HOME", root.to_str().unwrap()),
                    ("XDG_CONFIG_HOME", root.to_str().unwrap()),
                ],
                None,
            )
            .unwrap();
            let child = pty.get_child_pid();
            let flags = unsafe { libc::fcntl(pty.master_fd(), libc::F_GETFL) };
            assert!(flags >= 0);
            assert_eq!(
                unsafe { libc::fcntl(pty.master_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) },
                0
            );
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut wire = vec![];
            let mut reads = 0;
            let mut eof = false;
            let mut code = None;
            while Instant::now() < deadline {
                let mut data = [0u8; 4096];
                let n =
                    unsafe { libc::read(pty.master_fd(), data.as_mut_ptr().cast(), data.len()) };
                if n > 0 {
                    reads += 1;
                    wire.extend_from_slice(&data[..n as usize]);
                } else if n == 0
                    || std::io::Error::last_os_error().raw_os_error() == Some(libc::EIO)
                {
                    eof = true;
                }
                code = pty.exited_code();
                if eof && code.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(eof, "PTY EOF missing pid={child}");
            assert_eq!(
                code,
                Some(0),
                "owner cleanup pid={child} stat={:?}",
                std::fs::read_to_string(format!("/proc/{child}/stat"))
            );
            assert_eq!(wire, format!("{text}X\r\n\r\n").into_bytes());
            let t = verify(text, width, &wire, partition);
            println!("FROST_RICH_PTY fixture={name} partition={partition} pid={child} eof={eof} exit=0 exact_wire={} exact_copy=true history_bytes={} pty_reads={reads} wire_hex={}",wire.len(),t.scrollback.retained_bytes(),wire.iter().map(|b|format!("{b:02x}")).collect::<String>());
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn rich_reset_scope_bounded_copy_and_width_refusal_are_explicit() {
    let mut t = TerminalState::new(8, 2);
    assert!(t.enable_native_grapheme_model());
    t.process_input("e\u{301}".as_bytes());
    assert!(t.native_grapheme_copy_columns(0, 0..1, 2).is_err());
    let scope = t.native_rich.as_ref().unwrap().scope;
    t.process_input(b"\x1bc");
    assert_ne!(t.native_rich.as_ref().unwrap().scope, scope);
    assert!(t.native_rich_enabled);
    // Frost5e50 RIS clears prior history, then clear_screen snapshots the
    // visible row into new history. Preserve that existing owner policy.
    let reset_history = t.scrollback.len();
    assert!(reset_history > 0);
    assert_eq!(
        t.native_grapheme_copy_columns(reset_history, 0..1, 16)
            .unwrap(),
        " "
    );
    // The visible row archived by clear_screen owns the original cluster,
    // independently of the empty row in the new scope.
    assert_eq!(
        jterm_engine::native_rich_text::NativeRichRow::retained_cluster(&t.scrollback[0], 0),
        Some("e\u{301}")
    );
    assert_eq!(
        t.native_grapheme_copy_columns(0, 0..1, 3).unwrap(),
        "e\u{301}"
    );
    assert!(t.native_grapheme_copy_columns(0, 0..1, 2).is_err());
    t.process_input("e\u{301}X\r\n\r\n".as_bytes());
    assert_eq!(
        t.native_grapheme_copy_columns(reset_history, 0..2, 64)
            .unwrap(),
        "e\u{301}X"
    );
    t.process_input(b"\x1b[3J");
    assert!(t.scrollback.is_empty());
    assert_eq!(t.native_grapheme_copy_columns(0, 0..1, 3).unwrap(), " ");
    let mut unplaced = TerminalState::new(8, 2);
    assert!(unplaced.enable_native_grapheme_model());
    unplaced.process_input("🇨🇳".as_bytes());
    assert_eq!(
        unplaced
            .native_rich
            .as_ref()
            .unwrap()
            .report
            .needs_placement,
        1
    );
    // This width-changing corpus is explicitly NOT a passing rich route.
}

#[test]
fn actual_ui_copy_live_rectangle_and_frozen_inline_annotation() {
    for (_, text, width) in FIXTURES {
        let mut t = TerminalState::new(12, 4);
        assert!(t.enable_native_grapheme_model());
        t.process_input(format!("{text}X").as_bytes());
        t.selection = Some(Selection {
            anchor: (0, 0),
            active: (0, width),
            mode: SelectionMode::Normal,
        });
        assert_eq!(
            t.copy_selection().as_deref(),
            Some(format!("{text}X").as_str())
        );
        #[cfg(feature = "native-grapheme-stable")]
        assert!(!t.selection_clipboard_is_unsafe(&t.copy_selection().unwrap()));
        t.selection = Some(Selection {
            anchor: (0, width - 1),
            active: (0, width - 1),
            mode: SelectionMode::Block,
        });
        assert_eq!(t.copy_selection().as_deref(), Some(text));
        let viewport = t.get_projected_viewport(true);
        let frozen = InlineTextSelection {
            highlight_revision: Some(viewport.view_revision()),
            viewport: viewport.as_ref().clone(),
            range: Selection {
                anchor: (0, 0),
                active: (0, width),
                mode: SelectionMode::Normal,
            },
            dragging: false,
        };
        assert_eq!(frozen.copy().as_deref(), Some(format!("{text}X").as_str()));
        t.process_input(b"\rREPLACED");
        assert_eq!(
            frozen.copy().as_deref(),
            Some(format!("{text}X").as_str()),
            "frozen rows must retain original annotation after source overwrite"
        );
        let fresh = t.get_projected_viewport(true);
        assert!(fresh.native_clusters.is_empty());
    }
}

#[test]
fn actual_projected_copy_uses_original_clusters_and_keeps_stale_plan_guard() {
    for (_, text, width) in FIXTURES {
        let mut t = TerminalState::new(20, 8);
        assert!(t.enable_native_grapheme_model());
        t.process_input(format!("\x1b]133;A\x07$ \x1b]133;B\x07one\r\n\x1b]133;C\x07SECRET\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07two\r\n\x1b]133;C\x07{text}X\r\n\x1b]133;D;0\x07").as_bytes());
        let mut policy = ProjectionPolicy::new();
        assert!(policy.collapse(t.command_zones[0].id));
        let mut state = ProjectionViewState::new();
        let view = t.get_projected_viewport_with_state(true, &policy, &mut state);
        assert_eq!(view.mode, ProjectionMode::Transformed);
        let (row, col) = view
            .cells()
            .iter()
            .enumerate()
            .find_map(|(r, cells)| {
                cells
                    .iter()
                    .enumerate()
                    .find_map(|(i, c)| {
                        (c.character == text.chars().next().unwrap()
                            && cells.get(i + width).is_some_and(|x| x.character == 'X'))
                        .then_some(i)
                    })
                    .map(|c| (r, c))
            })
            .unwrap();
        t.start_selection_in_projection(&view, (row, col), SelectionMode::Normal);
        t.update_selection_in_projection(&view, (row, col + width));
        assert_eq!(
            t.copy_selection().as_deref(),
            Some(format!("{text}X").as_str())
        );
        #[cfg(feature = "native-grapheme-stable")]
        assert!(!t.selection_clipboard_is_unsafe(&t.copy_selection().unwrap()));
        t.start_selection_in_projection(&view, (row, col + width - 1), SelectionMode::Block);
        t.update_selection_in_projection(&view, (row, col + width - 1));
        assert_eq!(t.copy_selection().as_deref(), Some(text));
        // Keep the established source-revision refusal rather than reading a
        // fresh annotation through an old projected selection.
        t.history_revision = t.history_revision.wrapping_add(1);
        assert_eq!(t.copy_selection(), None);
    }
}

#[test]
fn explicit_reversible_width_preserves_contracted_copy_and_literal_cpr_at_every_fragment() {
    for partition in 0..3 {
        let mut terminal = TerminalState::new(8, 2);
        assert!(terminal.enable_native_grapheme_layout(NativeGraphemeLayout::ReversibleWidth));
        let text = "A☕\u{fe0e}Z";
        let pieces: Vec<&[u8]> = match partition {
            0 => vec![text.as_bytes()],
            1 => text
                .char_indices()
                .map(|(at, ch)| &text.as_bytes()[at..at + ch.len_utf8()])
                .collect(),
            _ => text.as_bytes().chunks(1).collect(),
        };
        for piece in pieces {
            terminal.process_input(piece);
        }
        assert_eq!(
            terminal.native_rich.as_ref().unwrap().report,
            Default::default()
        );
        assert_eq!(
            terminal.native_grapheme_copy_columns(0, 0..3, 64).unwrap(),
            text
        );
        assert_eq!(
            terminal.native_grapheme_copy_columns(0, 1..2, 64).unwrap(),
            "☕\u{fe0e}"
        );
        terminal.selection = Some(Selection {
            anchor: (0, 0),
            active: (0, 2),
            mode: SelectionMode::Normal,
        });
        assert_eq!(terminal.copy_selection().as_deref(), Some(text));
        assert_eq!(
            terminal.selection_clipboard_is_unsafe(text),
            !cfg!(feature = "native-grapheme-stable"),
            "the contracted selection requires compiled-in clipboard certification"
        );
        terminal.process_input(b"\x1b[6n");
        assert_eq!(terminal.output_buffer, b"\x1b[1;4R");
        assert!(!terminal.enable_native_grapheme_layout(NativeGraphemeLayout::InRowGrowth));
        let scope = terminal.native_rich.as_ref().unwrap().scope;
        terminal.process_input(b"\x1bc");
        let state = terminal.native_rich.as_ref().unwrap();
        assert_eq!(state.layout, NativeGraphemeLayout::ReversibleWidth);
        assert_ne!(state.scope, scope);
    }
}

#[test]
fn released_retraction_route_restores_the_original_styled_tail() {
    let mut terminal = TerminalState::new(8, 2);
    assert!(terminal.enable_native_grapheme_layout(NativeGraphemeLayout::InRowRetraction));
    terminal.process_input(b"\x1b[1;3H\x1b[31mQ\x1b[0m\x1b[1;2H");
    let original_tail = *terminal.vt.screen.grid.get(0, 2);

    terminal.process_input("☕".as_bytes());
    assert!(terminal.vt.screen.grid.get(0, 2).flags.wide_continuation());
    for byte in "\u{fe0e}".as_bytes().chunks(1) {
        terminal.process_input(byte);
    }

    let state = terminal.native_rich.as_ref().unwrap();
    assert_eq!(state.layout, NativeGraphemeLayout::InRowRetraction);
    assert_eq!(state.report, Default::default());
    assert!(state.pending_refusal.is_none());
    assert_eq!(*terminal.vt.screen.grid.get(0, 2), original_tail);
    assert_eq!(
        terminal.native_grapheme_copy_columns(0, 1..3, 64).unwrap(),
        "☕\u{fe0e}Q"
    );
    terminal.process_input(b"\x1b[6n");
    assert_eq!(terminal.output_buffer, b"\x1b[1;3R");
}
