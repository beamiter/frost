//! Real Bash/readline state, through Frost's search reducers and split path.
//! No compositor is required; this does not test Iced widget focus or OS IME.
use super::*;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const CHILD: &str = "FROST_READLINE_TEST_CHILD";
const TEST: &str =
    "readline_preservation_tests::search_and_split_preserve_readline_draft_cursor_and_undo";

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// Keep PTY ownership alive until its child is reaped, including on assertion
// failure. Production Drop intentionally uses an asynchronous UI-safe reaper;
// this short-lived test process must not exit before that cleanup completes.
struct TestApp(Frost);
impl std::ops::Deref for TestApp {
    type Target = Frost;
    fn deref(&self) -> &Frost {
        &self.0
    }
}
impl std::ops::DerefMut for TestApp {
    fn deref_mut(&mut self) -> &mut Frost {
        &mut self.0
    }
}
impl Drop for TestApp {
    fn drop(&mut self) {
        for session in &mut self.0.sessions {
            if session.pty_is_alive() {
                let pid = session.child_pid;
                // The unreaped child still pins its PID and session PGID.
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let mut any_alive = false;
            for session in &mut self.0.sessions {
                // Do not short-circuit: every Pty must observe/reap its child.
                any_alive |= session.pty_is_alive();
            }
            if !any_alive || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

// Run in a subprocess rather than mutating HOME/XDG in the parallel test runner.
#[test]
fn search_and_split_preserve_readline_draft_cursor_and_undo() {
    if let Some(root) = std::env::var_os(CHILD) {
        run_child(Path::new(&root));
        return;
    }
    assert!(
        Path::new("/bin/bash").is_file(),
        "this regression requires Bash/readline"
    );
    let root = Scratch(std::env::temp_dir().join(format!(
        "frost-readline-{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    )));
    std::fs::create_dir_all(&root.0).unwrap();
    // Match the history reader's private-parent requirement even with umask 002.
    std::fs::set_permissions(&root.0, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .env(CHILD, &root.0)
        .env("HOME", &root.0)
        .env("XDG_CONFIG_HOME", root.0.join("config"))
        .env("XDG_CACHE_HOME", root.0.join("cache"))
        .env("XDG_DATA_HOME", root.0.join("data"))
        .env("XDG_STATE_HOME", root.0.join("state"))
        .env("XDG_RUNTIME_DIR", &root.0)
        .env("INPUTRC", "/dev/null")
        .env("LC_ALL", "C")
        .env_remove("BASH_ENV")
        .env_remove("ENV")
        .current_dir(&root.0)
        .spawn()
        .unwrap();
    // Each PTY observation is bounded below. Let the child unwind normally on
    // failure so TestApp can reap its shells; the CI job owns the outer timeout.
    let status = child.wait().unwrap();
    assert!(
        status.success(),
        "isolated readline regression failed: {status}"
    );
}

fn quote(path: &Path) -> String {
    format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''"))
}

fn run_child(root: &Path) {
    let rc = root.join("bashrc");
    std::fs::write(&rc, include_str!("../scripts/readline-preservation.bash")).unwrap();
    let wrapper = root.join("fixture-shell");
    std::fs::write(
        &wrapper,
        format!(
        "#!/bin/sh\nexport FROST_READLINE_REPORT={}\nexec /bin/bash --noprofile --rcfile {} -i\n",
        quote(root), quote(&rc)
    ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    for mode in [config::TerminalMode::Block, config::TerminalMode::Chat] {
        let config = Config {
            shell: Some(wrapper.to_str().unwrap().to_owned()),
            restore_session: false,
            terminal_mode: Some(mode),
            ascii_organism_enabled: false,
            ..Config::default()
        };
        let make = || {
            let (mut app, _startup) = Frost::new(
                config.clone(),
                false,
                None,
                None,
                Arc::new(parking_lot::Mutex::new(
                    native_enter::NativeEnterOwnership::default(),
                )),
            );
            // This isolated fixture does not persist sessions or execute startup Tasks.
            app.is_first_instance = false;
            app.focused = true;
            TestApp(app)
        };
        let mut app = make();
        let mut control = make();
        wait_prompt(&mut app, 0);
        wait_prompt(&mut control, 0);
        // Two readline edit groups, with the cursor deliberately in the middle.
        // Never submit this line. Ctrl-_ below must undo the inserted Q.
        for target in [&mut app, &mut control] {
            send(target, 0, b"printf KEEPxyz");
            let _ = snapshot(target, 0, root);
            send(target, 0, b"\x02\x02\x02Q");
        }
        let before = snapshot(&mut app, 0, root);
        assert_eq!(before, snapshot(&mut control, 0, root));
        assert_eq!(before.1, "printf KEEPQxyz");
        assert_eq!(before.0, "printf KEEPQ".len());
        let original = (
            app.sessions[0].id,
            app.sessions[0].master_fd,
            app.sessions[0].child_pid,
            Arc::clone(&app.sessions[0].ime_identity),
        );
        let cursor = app.sessions[0].terminal.get_cursor_pos();
        let original_cols = app.sessions[0].terminal.vt.screen.grid.cols();
        assert!(app.sessions[0].terminal.scrollback_len() > 0);

        check_history_frequency_shortcut(&mut app, root);
        check_quick_path_copy(&mut app);
        assert_eq!(app.sessions[0].terminal.get_cursor_pos(), cursor);
        assert_eq!(
            snapshot(&mut app, 0, root),
            before,
            "history controls stayed out of readline"
        );
        // The preceding snapshot pumps Bash redraws. Compare the cursor
        // across the next operation without another PTY read.
        let cursor = app.sessions[0].terminal.get_cursor_pos();
        check_tab_switcher(&mut app);
        assert_eq!(app.sessions[0].terminal.get_cursor_pos(), cursor);
        assert_eq!(
            snapshot(&mut app, 0, root),
            before,
            "switcher keys stayed out of the shell"
        );

        // snapshot pumps asynchronous Bash redraws. Compare the live cursor
        // across each UI operation without crossing a separate PTY read.
        let cursor = app.sessions[0].terminal.get_cursor_pos();
        let _ = app
            .dispatch_command(keybindings::Command::SearchOpen)
            .unwrap();
        let _ = app.update(Message::SearchInput("needle".into()));
        assert!(!app.search.matches.is_empty());
        check_find_copy(&mut app);
        // A rejected IME edit must leave the diagnostic visible and the
        // previous query intact until the next accepted edit.
        let selected = app.search.current_match();
        let _ = app.update(Message::SearchInput("👩\u{200d}💻".into()));
        assert_eq!(app.search.query, "needle");
        assert_eq!(app.search.current_match(), selected);
        assert!(app.search.feedback(false, false).error.is_some());
        let _ = app.update(Message::SearchInput("needle".into()));
        assert!(app.search.feedback(false, false).error.is_none());
        // A retained Find field yields keys to this fallback on blur.
        // Neither the search nor the shell may act on a late press.
        {
            use keyboard::{key::Named, Key, Modifiers};
            let selected = app.search.current_match();
            let _ = app.update(Message::Focus(false));
            for (key, modifiers) in [
                (Named::Enter, Modifiers::CTRL),
                (Named::Backspace, Modifiers::NONE),
                (Named::Escape, Modifiers::NONE),
            ] {
                assert!(app.handle_search_key(&Key::Named(key), modifiers, None));
                assert!(app.search.is_open);
                assert_eq!(app.search.query, "needle");
                assert_eq!(app.search.current_match(), selected);
            }
            let _ = app.update(Message::Focus(true));
        }
        let _ = app
            .dispatch_command(keybindings::Command::SearchNext)
            .unwrap();
        let _ = app
            .dispatch_command(keybindings::Command::SearchClose)
            .unwrap();
        assert!(!app.search.is_open);
        assert_eq!(app.sessions[0].terminal.get_cursor_pos(), cursor);
        assert_eq!(snapshot(&mut app, 0, root), before);

        if config.is_block_mode() {
            let cursor = app.sessions[0].terminal.get_cursor_pos();
            check_comparison_keys(&mut app);
            assert_eq!(app.sessions[0].terminal.get_cursor_pos(), cursor);
            assert_eq!(
                snapshot(&mut app, 0, root),
                before,
                "review keys stayed out of readline"
            );

            let cursor = app.sessions[0].terminal.get_cursor_pos();
            check_workflow_navigation(&mut app, root);
            assert_eq!(app.sessions[0].terminal.get_cursor_pos(), cursor);
            assert_eq!(
                snapshot(&mut app, 0, root),
                before,
                "workflow paging preserved the readline draft and cursor"
            );
            check_block_navigation(&mut app);
            check_block_query_recovery(&mut app);
            assert_eq!(
                snapshot(&mut app, 0, root),
                before,
                "block browsing and copy shortcuts preserved the readline draft and cursor"
            );
        }

        let _ = app
            .dispatch_command(keybindings::Command::TerminalSplitVertical)
            .unwrap();
        assert_eq!(app.sessions.len(), 2);
        assert_eq!(app.active, 1);
        assert!(app.sessions[0].terminal.vt.screen.grid.cols() < original_cols);
        assert!(app.history_reflow_sessions.contains(&original.0));
        wait_prompt(&mut app, 1);
        assert_eq!(
            snapshot(&mut app, 1, root),
            (0, String::new()),
            "new PTY must not inherit draft"
        );
        if config.is_block_mode() {
            // The new pane inherits the search options, but never the old hits.
            let _ = app.update(Message::BlockBrowse);
            let open = app.block_search.as_ref().unwrap();
            assert_eq!(open.session_id, app.sessions[1].id);
            assert_eq!(open.query, "@exit:0 needle");
            assert!(open.one_per_block);
            assert!(open.hits.is_empty());
            assert!(!open.show_context);
            let _ = app.update(context_toggle());
            assert!(app.block_search.as_ref().unwrap().show_context);
            let _ = app.update(Message::BlockSearchReset);
            let reset = app.block_search.as_ref().unwrap();
            assert!(!reset.one_per_block && !reset.show_context);
            let _ = app.update(Message::BlockBrowse);
            assert!(app.block_search.is_none());
        }
        app.focus_prev_pane();
        assert_eq!(app.active, 0);
        let _ = app.update(Message::BlockGoLive);
        let due = Instant::now();
        app.history_reflow_due = Some(due);
        let _ = app.update(Message::HistoryReflowTick(due - Duration::from_millis(1)));
        assert_eq!(app.history_reflow_due, Some(due));
        assert!(app.history_reflow_sessions.contains(&original.0));
        let _ = app.update(Message::HistoryReflowTick(due));
        assert!(
            !app.history_reflow_sessions.contains(&original.0),
            "history normalization completed"
        );
        assert_eq!(app.sessions[0].id, original.0);
        assert_eq!(app.sessions[0].master_fd, original.1);
        assert_eq!(app.sessions[0].child_pid, original.2);
        assert!(Arc::ptr_eq(&app.sessions[0].ime_identity, &original.3));
        assert_eq!(
            snapshot(&mut app, 0, root),
            before,
            "resize must preserve readline cursor and draft"
        );

        send(&mut app, 0, b"\x1f");
        send(&mut control, 0, b"\x1f");
        let undone = snapshot(&mut app, 0, root);
        assert_eq!(
            undone,
            (11, "printf KEEPxyz".to_owned()),
            "Undo must remove only the inserted Q"
        );
        assert_eq!(
            undone,
            snapshot(&mut control, 0, root),
            "UI operations must preserve readline Undo"
        );
        assert_eq!(
            snapshot(&mut app, 1, root),
            (0, String::new()),
            "Undo stayed with original PTY"
        );
        check_paste_order(&mut app, root, &undone);
        check_pane_switcher(&mut app, root, &undone);

        // Resize the live grid without changing width. No history-reflow
        // tick is scheduled, and we deliberately do not pump PTY output.
        let _ = app
            .dispatch_command(keybindings::Command::SearchOpen)
            .unwrap();
        let _ = app.update(Message::SearchInput("needle".into()));
        assert!(!app.search_dirty);
        let (cols, rows) = app.sessions[0].terminal.get_dimensions();
        assert!(app.resize_session(0, cols, rows + 1).is_none());
        assert!(app.search_dirty);
        assert!(!app.search.can_present(original.0, app.search_dirty));
        let _ = app.update(Message::SearchNavigate(search::FindMove::Next));
        assert!(!app.search_dirty);
        assert!(app.search.can_present(original.0, app.search_dirty));
        let _ = app.dispatch_command(keybindings::Command::SearchClose);

        // Duplicate a background tab whose mode differs from both the saved
        // default and the active view. Its protected title stays masked.
        let _ = app.update(Message::SetTerminalMode(config::TerminalMode::Shell));
        app.tabs[0].private_title = true;
        let source_id = app.tabs[0].id;
        let pane_id = app.sessions[1].id;
        assert!(app.pane_title_details(1).is_none());
        assert_eq!(app.pane_close_label(pane_id), "Private");
        app.pane_drag = Some(PaneDrag {
            session_id: app.sessions[1].id,
            target: None,
        });
        app.finish_pane_promotion(None);
        assert_eq!(app.active_tab, 1);
        assert_eq!(app.tab_label(1), "Private");
        assert_eq!(
            app.config.effective_terminal_mode(),
            config::TerminalMode::Shell
        );
        let _ = app.update(Message::SetTerminalMode(config::TerminalMode::Unified));
        app.tabs[1].private_title = false;
        assert_eq!(app.pane_close_label(pane_id), app.sessions[1].label());
        assert_eq!(app.pane_close_label(original.0), "Private");
        let _ = app.update(Message::TabMenuOpen(source_id, iced::Point::ORIGIN));
        let _ = app.update(Message::TabMenuAction(source_id, TabMenuAction::Duplicate));
        assert_eq!(app.tabs.len(), 3);
        assert_eq!(app.tab_label(0), "Private");
        assert_eq!(app.tab_label(app.active_tab), "Private");
        assert_eq!(app.config.default_terminal_mode(), mode);
        assert_eq!(
            app.config.effective_terminal_mode(),
            config::TerminalMode::Shell
        );
        assert!(!app.sessions[app.active].projection_block_mode);
        assert_eq!(snapshot(&mut app, 0, root), undone);
        check_recent_tabs(&mut app);
        assert_eq!(snapshot(&mut app, 0, root), undone);
        check_tab_menu_retirement(&mut app);
        check_tab_switcher_batch(&mut app, root);
    }
}

fn named_press(
    named: keyboard::key::Named,
    code: keyboard::key::Code,
    modifiers: keyboard::Modifiers,
    repeat: bool,
) -> Message {
    Message::Key(
        keyboard::Event::KeyPressed {
            key: keyboard::Key::Named(named),
            modified_key: keyboard::Key::Named(named),
            physical_key: keyboard::key::Physical::Code(code),
            location: keyboard::Location::Standard,
            modifiers,
            text: None,
            repeat,
        },
        None,
    )
}

fn press_y(modifiers: keyboard::Modifiers, repeat: bool) -> Message {
    use keyboard::{
        key::{Code, Physical},
        Key, Location,
    };
    Message::Key(
        keyboard::Event::KeyPressed {
            key: Key::Character("y".into()),
            modified_key: Key::Character("y".into()),
            physical_key: Physical::Code(Code::KeyY),
            location: Location::Standard,
            modifiers,
            text: None,
            repeat,
        },
        None,
    )
}

fn release_y() -> Message {
    use keyboard::{
        key::{Code, Physical},
        Key, Location, Modifiers,
    };
    Message::Key(
        keyboard::Event::KeyReleased {
            key: Key::Character("y".into()),
            modified_key: Key::Character("y".into()),
            physical_key: Physical::Code(Code::KeyY),
            location: Location::Standard,
            modifiers: Modifiers::NONE,
        },
        None,
    )
}

fn check_find_copy(app: &mut Frost) {
    use keyboard::Modifiers;
    use search::FindCopy;
    let session_id = app.sessions[app.active].id;
    let request = |app: &Frost| find_copy::Request {
        session_id,
        identity: app.search.copy_identity(),
        part: FindCopy::Match,
    };
    // Ctrl+V can beat creation of the Find widget. The read is asynchronous,
    // and a late completion must never replace another pane's query.
    let hit = app.search.current_match();
    let paste_window = app.owner_window.unwrap_or_else(iced::window::Id::unique);
    let physical = keyboard::key::Physical::Code(keyboard::key::Code::KeyV);
    let _ = app.update(Message::CapturedPastePress(paste_window, physical));
    let held = keyboard::Event::KeyPressed {
        key: keyboard::Key::Character("v".into()),
        modified_key: keyboard::Key::Character("v".into()),
        physical_key: physical,
        location: keyboard::Location::Standard,
        modifiers: Modifiers::NONE,
        text: Some("v".into()),
        repeat: true,
    };
    assert!(app.clipboard_key_hold.consumes_repeat(&held));
    let _ = app.update(Message::CapturedKeyRelease(paste_window, physical));
    assert!(!app.clipboard_key_hold.consumes_repeat(&held));
    assert_eq!(app.search.query, "needle");
    let pending = app.search.begin_opening_paste();
    let _ = app.update(Message::SearchNavigate(search::FindMove::Next));
    assert_eq!(app.search.current_match(), hit);
    let _ = app.update(Message::SearchOpeningPaste(
        session_id.wrapping_add(1),
        pending,
        Some("wrong session".into()),
    ));
    assert!(!app.search.opening_paste_pending());
    assert_eq!(app.search.query, "needle");
    let pending = app.search.begin_opening_paste();
    let _ = app.update(Message::SearchOpeningPaste(
        session_id,
        pending,
        Some("need".into()),
    ));
    assert_eq!(app.search.query, "need");
    assert!(!app.search.matches.is_empty());
    let _ = app.update(Message::SearchInput("needle".into()));
    let step = |mods, repeat| {
        named_press(
            keyboard::key::Named::F3,
            keyboard::key::Code::F3,
            mods,
            repeat,
        )
    };
    // The first hit is in scrollback. When it isn't visible yet the first
    // F3 reveals it, then Shift+F3 wraps back to the last occurrence.
    assert!(app.search.matches.len() > 1);
    app.search.preview_without_navigation();
    let before = app.search.copy_identity();
    let _ = app.update(step(Modifiers::NONE, false));
    assert_eq!(app.search.current_match(), hit);
    let after = app.search.copy_identity();
    assert!(!Arc::ptr_eq(&before, &after));
    let _ = app.update(step(Modifiers::NONE, true));
    assert!(Arc::ptr_eq(&after, &app.search.copy_identity()));
    let _ = app.update(step(Modifiers::SHIFT, false));
    assert_eq!(
        app.search.current_match().as_ref(),
        app.search.matches.last()
    );
    let _ = app.update(step(Modifiers::NONE, false));
    assert_eq!(app.search.current_match(), hit);
    use keyboard::key::{Code, Named};
    let first = hit.unwrap().line;
    let last = app.search.matches.last().unwrap().line;
    let next = app
        .search
        .matches
        .iter()
        .find(|m| m.line > first)
        .unwrap()
        .line;
    for (key, code, line) in [
        (Named::End, Code::End, last),
        (Named::Home, Code::Home, first),
        (Named::ArrowDown, Code::ArrowDown, next),
        (Named::ArrowUp, Code::ArrowUp, first),
        (Named::ArrowUp, Code::ArrowUp, last),
        (Named::ArrowDown, Code::ArrowDown, first),
    ] {
        let _ = app.update(named_press(key, code, Modifiers::CTRL, false));
        assert_eq!(app.search.current_match().unwrap().line, line);
        let identity = app.search.copy_identity();
        let _ = app.update(named_press(key, code, Modifiers::NONE, true));
        assert!(Arc::ptr_eq(&identity, &app.search.copy_identity()));
        assert_eq!(app.search.query, "needle");
    }
    assert_eq!(app.search.current_match(), hit);
    // The confirmation may arrive immediately after the final digit. A
    // held confirmation must not also navigate in the restored query.
    let open = find_number::Action::Open(app.search.copy_identity());
    let _ = app.update(Message::SearchNumber(open));
    let token = app.search.number.as_ref().unwrap().token.clone();
    let _ = app.update(Message::SearchNumber(find_number::Action::Edit(
        token,
        "２".into(),
    )));
    let enter = |repeat| named_press(Named::Enter, Code::Enter, Modifiers::NONE, repeat);
    let _ = app.update(enter(false));
    assert!(app.search.number.is_none());
    assert_eq!(app.search.current_match_index, 1);
    let _ = app.update(enter(true));
    assert_eq!(app.search.current_match_index, 1);
    let _ = app.update(named_press(Named::Home, Code::Home, Modifiers::CTRL, false));
    assert_eq!(app.search.current_match(), hit);
    let copy = request(app);
    let _ = app.update(Message::SearchCopy(copy.clone()));
    assert!(app.toasts.last().is_some_and(|t| t.text == "Copied match"));
    let _ = app.update(press_y(Modifiers::CTRL | Modifiers::ALT, false));
    let expected = format!("Copied {} matching rows", app.search.matching_rows);
    assert!(app.toasts.last().is_some_and(|t| t.text == expected));
    assert_eq!(app.search.current_match(), hit);
    let _ = app.update(release_y());
    let all_hits = Modifiers::CTRL | Modifiers::ALT | Modifiers::SHIFT;
    let _ = app.update(press_y(all_hits, false));
    let expected = format!("Copied {} matches", app.search.matches.len());
    assert!(app.toasts.last().is_some_and(|t| t.text == expected));
    assert_eq!(app.search.current_match(), hit);
    let _ = app.update(release_y());
    let _ = app.update(press_y(Modifiers::CTRL | Modifiers::SHIFT, false));
    assert!(app
        .toasts
        .last()
        .is_some_and(|t| t.text == "Copied terminal row"));
    assert_eq!(app.search.current_match(), hit);
    let _ = app.update(press_y(Modifiers::CTRL, true));
    let _ = app.update(release_y());
    assert!(app
        .toasts
        .last()
        .is_some_and(|t| t.text == "Copied terminal row"));

    assert_eq!(
        app.find_copy_feedback(),
        Some(("Copied terminal row", false))
    );
    assert_eq!(
        app.toasts
            .iter()
            .filter(|toast| matches!(toast.kind, ToastKind::FindCopy { .. }))
            .count(),
        1
    );
    // Search input might change and return to the exact same visible row
    // between pointer down and the delayed action.
    let _ = app.update(Message::SearchInput("history".into()));
    let _ = app.update(Message::SearchInput("needle".into()));
    assert_eq!(app.search.current_match(), hit);
    assert!(app.find_copy_feedback().is_none());
    let _ = app.update(Message::SearchCopy(copy));
    let _ = app.update(Message::SearchCopy(find_copy::Request {
        session_id: session_id.wrapping_add(1),
        ..request(app)
    }));
    assert!(app
        .toasts
        .last()
        .is_some_and(|t| t.text == "Copied terminal row"));

    let _ = app.update(Message::SearchInput("nee\ndle".into()));
    let _ = app.update(Message::SearchNavigate(search::FindMove::Next));
    assert_eq!(app.search.current_match(), hit);
    assert!(app.search.query_rejected());
    assert!(!app
        .search
        .can_copy(&app.sessions[app.active].terminal, session_id, false));
    let _ = app.update(Message::SearchInput("needle".into()));
    assert!(app
        .search
        .can_copy(&app.sessions[app.active].terminal, session_id, false));
}

fn check_comparison_keys(app: &mut Frost) {
    use keyboard::{
        key::{Code, Named},
        Modifiers,
    };
    let original = app.sessions[0].block_selection.clone();
    let runs: Vec<_> = app.sessions[0]
        .terminal
        .command_zones
        .iter()
        .filter(|zone| zone.command.as_deref() == Some("check"))
        .map(|zone| zone.id)
        .collect();
    assert_eq!(runs.len(), 3);
    for (target, expected) in [(None, &runs[1..]), (Some(runs[1]), &runs[..2])] {
        app.sessions[0].block_selection.replace(target);
        let selection = app.sessions[0].block_selection.clone();
        // Dropping the task keeps this deterministic at the pending stage.
        let _ = app.block_compare_task(ComparisonSource::Previous, false);
        let review = app.block_review.as_ref().unwrap_or_else(|| {
            panic!(
                "previous run review for {target:?}: {:?}",
                app.toasts.last().map(|toast| &toast.text)
            )
        });
        assert_eq!(review.ids, expected);
        assert!(review.commands.is_none());
        // Even with the snapshot pending, holding Alt+1 or Alt+2 through
        // dismissal must not insert digits when Alt is released first.
        let (digit, code) = if target.is_none() {
            ("1", Code::Digit1)
        } else {
            ("2", Code::Digit2)
        };
        let side_key = |modifiers, repeat: bool| {
            let key = keyboard::Key::Character(digit.into());
            Message::Key(
                keyboard::Event::KeyPressed {
                    key: key.clone(),
                    modified_key: key,
                    physical_key: keyboard::key::Physical::Code(code),
                    location: keyboard::Location::Standard,
                    modifiers,
                    text: repeat.then(|| digit.into()),
                    repeat,
                },
                None,
            )
        };
        let _ = app.update(side_key(Modifiers::ALT, false));
        for (named, code) in [
            (Named::PageUp, Code::PageUp),
            (Named::PageDown, Code::PageDown),
            (Named::Home, Code::Home),
            (Named::End, Code::End),
            (Named::Enter, Code::Enter),
            (Named::Escape, Code::Escape),
        ] {
            let _ = app.update(named_press(named, code, Modifiers::NONE, false));
            assert_eq!(app.block_review.is_none(), named == Named::Escape);
            assert_eq!(app.sessions[0].block_selection, selection);
        }
        let _ = app.update(side_key(Modifiers::NONE, true));
    }
    app.sessions[0].block_selection = original;
}

fn check_history_frequency_shortcut(app: &mut Frost, root: &Path) {
    use keyboard::{
        key::{Code, Physical},
        Key, Location, Modifiers,
    };
    let records = ["build recent", "build often", "build often"]
        .into_iter()
        .map(
            |command| jterm_core::command_history::CommandHistoryRecord {
                command: command.into(),
                cwd: (command == "build often").then(|| "/project".into()),
                exit_code: 0,
                end_time_ms: None,
            },
        )
        .collect::<Vec<_>>();
    // Follow the real picker opening path so copy requests retain the active
    // attached pane's identity. The reader returns newest records first.
    let history_path = root.join("copy-history.jsonl");
    let mut history = String::new();
    for record in records.iter().rev() {
        history.push_str(&serde_json::to_string(record).unwrap());
        history.push('\n');
    }
    std::fs::write(&history_path, history).unwrap();
    std::fs::set_permissions(&history_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let source = &app.sessions[app.active];
    assert!(source.view_attachment.attached());
    assert!(!app.reference_private_title());
    let (mut picker, request) = history_picker::HistoryPickerState::begin_load(source.id, None);
    let snapshot = history_picker::HistoryPickerState::load_snapshot(&history_path);
    assert!(picker.finish_load(&request, &snapshot));
    app.history_picker = Some(picker);
    assert!(app.overlay_owns_editor_keys());
    let _ = app.update(Message::HistoryPickerInput("build".into()));
    let ctrl = Modifiers::CTRL;
    for (modifiers, repeat, frequent) in [
        (ctrl | Modifiers::SHIFT, false, false),
        (ctrl | Modifiers::ALT, false, false),
        (ctrl, false, true),
        (ctrl, true, true),
        (ctrl, false, false),
        (ctrl, true, false),
    ] {
        let _ = app.update(Message::Key(
            keyboard::Event::KeyPressed {
                key: Key::Character("r".into()),
                modified_key: Key::Character("r".into()),
                physical_key: Physical::Code(Code::KeyR),
                location: Location::Standard,
                modifiers,
                text: None,
                repeat,
            },
            None,
        ));
        let picker = app.history_picker.as_ref().expect("history stays open");
        assert_eq!(picker.frequent(), frequent);
        assert_eq!(picker.matching_runs(), 3);
        assert_eq!(picker.match_count(), if frequent { 2 } else { 3 });
        assert_eq!(picker.query(), "build");
        assert_eq!(
            picker.selected_command().as_deref(),
            Some(if frequent {
                "build often"
            } else {
                "build recent"
            })
        );
    }
    for (named, code, expected) in [
        (keyboard::key::Named::End, Code::End, "build often"),
        (keyboard::key::Named::Home, Code::Home, "build recent"),
    ] {
        let _ = app.update(named_press(named, code, ctrl, false));
        let picker = app.history_picker.as_ref().unwrap();
        assert_eq!(picker.selected_command().as_deref(), Some(expected));
        assert_eq!(picker.query(), "build");
    }
    check_history_copy(app);
    for (repeat, active) in [(false, true), (true, true), (false, false)] {
        let _ = app.handle_history_picker_key(&Key::Character("t".into()), ctrl, None, repeat);
        let state = app.history_picker.as_ref().unwrap();
        assert_eq!(state.recent(), active);
        assert_eq!(state.match_count(), if active { 0 } else { 3 });
    }
    let prefix = "@tree:/project @exit:0 build";
    let _ = app.update(Message::HistoryPickerInput(prefix.into()));
    for (mods, repeat, visible) in [
        (Modifiers::CTRL, false, false),
        (Modifiers::NONE, false, true),
        (Modifiers::NONE, true, true),
        (Modifiers::NONE, false, false),
    ] {
        let _ = app.update(named_press(
            keyboard::key::Named::F1,
            Code::F1,
            mods,
            repeat,
        ));
        let state = app.history_picker.as_ref().unwrap();
        assert_eq!(state.filter_help, visible);
        assert_eq!(state.query(), prefix);
        assert_eq!(state.match_count(), 2);
    }
    for (query, malformed) in [
        ("build\u{fffd}again", true),
        ("build\nagain", true),
        ("@tree:", true),
        ("@tree:/other", false),
    ] {
        let _ = app.update(Message::HistoryPickerInput(query.into()));
        let _ = app.handle_history_picker_key(
            &Key::Named(keyboard::key::Named::Enter),
            Modifiers::NONE,
            None,
            false,
        );
        let state = app.history_picker.as_ref().expect("edit after a miss");
        assert_eq!(state.query_error().is_some(), malformed);
        assert_eq!(state.match_count(), 0);
        assert!(state
            .copy_request(history_picker::CopyPart::Command)
            .is_none());
    }
    let _ = app.update(Message::HistoryPickerAction(
        history_picker::HistoryAction::Reset,
    ));
    let state = app.history_picker.as_ref().unwrap();
    assert_eq!(state.query(), "");
    assert_eq!(state.match_count(), 3);
    let _ = app.update(Message::HistoryPickerClose);
    assert!(!app.overlay_owns_editor_keys());
}

fn check_quick_path_copy(app: &mut Frost) {
    use keyboard::{key::Named, Key, Modifiers};
    let chord = Modifiers::CTRL | Modifiers::SHIFT;
    let args = Modifiers::CTRL | Modifiers::ALT;
    let locations = chord | Modifiers::ALT;
    let _ = app.open_command_palette();
    let mut quick = quick_select::QuickSelect::new();
    quick.scan("src/main.rs:3 src/main.rs:7:2 https://example.org/notes");
    app.palette.set_quick_select(quick);
    let epoch = app.palette.quick_epoch();
    let _ = app.handle_palette_key(&Key::Character("v".into()), Modifiers::CTRL, None, false);
    assert!(app.palette.awaiting_opening_paste());
    let _ = app.handle_palette_key(&Key::Named(Named::Enter), args, None, false);
    let _ = app.handle_palette_key(&Key::Named(Named::Enter), locations, None, false);
    let _ = app.update(Message::QuickSelectShortcut(
        epoch.clone(),
        widget_identity_scope::QuickShortcut::Slot(0),
        keyboard::key::Physical::Code(keyboard::key::Code::Digit1),
    ));
    let _ = app.update(Message::QuickSelectShortcut(
        epoch.clone(),
        widget_identity_scope::QuickShortcut::FileNames,
        keyboard::key::Physical::Code(keyboard::key::Code::KeyN),
    ));
    let _ = app.handle_palette_key(&Key::Named(Named::Enter), Modifiers::CTRL, None, false);
    let _ = app.handle_palette_key(&Key::Named(Named::Insert), Modifiers::NONE, None, false);
    assert!(app.palette.is_open);
    assert_eq!(app.palette.quick_select.as_ref().unwrap().marked_count(), 0);
    let _ = app.handle_palette_key(
        &Key::Named(Named::Insert),
        Modifiers::NONE,
        Some("0"),
        false,
    );
    assert!(!app.palette.awaiting_opening_paste());
    assert_eq!(app.palette.query(), "0");
    assert_eq!(app.palette.quick_select.as_ref().unwrap().marked_count(), 0);
    for (query, mods, repeat) in [
        ("type:url", args, false),
        ("glob:***", args, false),
        ("type:path", args, true),
        ("type:path", args | Modifiers::LOGO, false),
        ("type:url", chord, false),
        ("line:bad", chord, false),
        ("type:path", chord, true),
        ("type:path", Modifiers::SHIFT | Modifiers::ALT, false),
        ("type:url", locations, false),
        ("line:bad", locations, false),
        ("type:path", locations, true),
        ("type:path", locations | Modifiers::LOGO, false),
    ] {
        app.palette.set_query(query);
        let _ = app.handle_palette_key(&Key::Named(Named::Enter), mods, None, repeat);
        assert!(app.palette.accepts_quick_epoch(&epoch));
    }
    let mut stale = quick_select_panel::Batch::capture(&app.palette);
    stale.query = "line:3".into();
    let _ = app.update(Message::QuickSelectMatches(
        stale,
        command_palette::MatchFormat::Paths,
    ));
    assert!(app.palette.accepts_quick_epoch(&epoch));
    assert_eq!(
        app.palette
            .copy_matches(
                &epoch,
                &app.palette.quick_revision(),
                "type:path",
                command_palette::MatchFormat::Paths
            )
            .as_deref(),
        Some("src/main.rs"),
    );
    let original = quick_select_panel::Batch::capture(&app.palette);
    for repeat in [false, true] {
        let _ = app.handle_palette_key(&Key::Named(Named::Insert), Modifiers::NONE, None, repeat);
        assert_eq!(app.palette.quick_select.as_ref().unwrap().marked_count(), 1);
    }
    let _ = app.update(Message::QuickSelectMark(
        original.clone(),
        command_palette::MarkAction::Clear,
    ));
    let _ = app.update(Message::QuickSelectMatches(
        original,
        command_palette::MatchFormat::Lines,
    ));
    assert!(app.palette.is_open);
    app.palette.set_query("type:url");
    let picker = app.palette.quick_select.as_ref().unwrap();
    assert_eq!(picker.marked_count(), 1);
    assert_eq!(picker.visible_marked_count(), 0);
    assert_eq!(
        picker.copy_locations().as_deref(),
        Some(
            r#"[{"value":"src/main.rs:3","path":"src/main.rs","line":3,"column":null,"end_line":null}]"#
        )
    );
    assert_eq!(picker.copy_paths().as_deref(), Some("src/main.rs"));
    assert_eq!(picker.copy_args().as_deref(), Some("'src/main.rs'"));
    assert_eq!(
        picker.copy_at(0).as_deref(),
        Some("https://example.org/notes")
    );
    for (ch, expected) in [("m", 2), ("m", 1), ("u", 0)] {
        let _ = app.handle_palette_key(&Key::Character(ch.into()), Modifiers::CTRL, None, false);
        assert_eq!(
            app.palette.quick_select.as_ref().unwrap().marked_count(),
            expected
        );
    }
    app.palette.set_query("type:path");
    let _ = app.handle_palette_key(&Key::Named(Named::Enter), chord, None, false);
    assert!(!app.palette.is_open);

    for mods in [args, locations] {
        let _ = app.open_command_palette();
        let mut quick = quick_select::QuickSelect::new();
        quick.scan("./draft.rs:4");
        app.palette.set_quick_select(quick);
        let _ = app.handle_palette_key(&Key::Named(Named::Enter), mods, None, false);
        assert!(!app.palette.is_open);
    }
}

fn check_history_copy(app: &mut Frost) {
    use history_picker::{CopyFeedback, CopyPart};
    use keyboard::{
        key::{Code, Named},
        Modifiers,
    };

    let feedback = |app: &Frost| {
        let picker = app
            .history_picker
            .as_ref()
            .expect("copy keeps history open");
        assert_eq!(picker.query(), "build");
        picker.copy_feedback()
    };
    let down = || named_press(Named::ArrowDown, Code::ArrowDown, Modifiers::NONE, false);
    let command = Modifiers::CTRL;
    let directory = command | Modifiers::SHIFT;

    // The newest record lacks a directory. Both older runs have one.
    let _ = app.update(press_y(directory, false));
    assert_eq!(feedback(app), Some(CopyFeedback::NoDirectory));
    let _ = app.update(release_y());
    let _ = app.update(down());
    assert_eq!(feedback(app), None);

    let _ = app.update(press_y(command, false));
    assert_eq!(feedback(app), Some(CopyFeedback::Command));
    assert!(app.history_picker.as_ref().unwrap().copy_key_claimed);
    let _ = app.update(press_y(directory, true));
    assert_eq!(feedback(app), Some(CopyFeedback::Command));
    let _ = app.update(release_y());
    let _ = app.update(press_y(directory, true));
    assert!(!app.history_picker.as_ref().unwrap().copy_key_claimed);
    assert_eq!(feedback(app), Some(CopyFeedback::Command));
    let _ = app.update(press_y(directory, false));
    assert_eq!(feedback(app), Some(CopyFeedback::Directory));

    let picker = app.history_picker.as_ref().unwrap();
    let click = picker.copy_request(CopyPart::Command).unwrap();
    let _ = app.update(Message::Focus(false));
    let blurred = feedback(app);
    let _ = app.update(Message::HistoryPickerCopy(click));
    let _ = app.update(press_y(command, false));
    assert_eq!(feedback(app), blurred);
    assert!(!app.history_picker.as_ref().unwrap().copy_key_claimed);
    let _ = app.update(release_y());
    let _ = app.update(Message::Focus(true));

    let picker = app.history_picker.as_ref().unwrap();
    let click = picker.copy_request(CopyPart::Command).unwrap();
    let path = picker.copy_request(CopyPart::Directory).unwrap();
    let _ = app.update(Message::HistoryPickerCopy(click.clone()));
    assert_eq!(feedback(app), Some(CopyFeedback::Command));
    let _ = app.update(Message::HistoryPickerCopy(path));
    assert_eq!(feedback(app), Some(CopyFeedback::Directory));

    // A different execution of the same command and cwd must reject the
    // old button message even though both rows display identical text.
    let _ = app.update(down());
    assert_eq!(feedback(app), None);
    let _ = app.update(Message::HistoryPickerCopy(click));
    assert_eq!(feedback(app), None);
}

fn check_workflow_navigation(app: &mut Frost, root: &Path) {
    use keyboard::{
        key::{Code, Named},
        Modifiers,
    };
    use workflow_picker::{WorkflowOverlay, WorkflowPickerState};

    fn picker(app: &Frost) -> &WorkflowPickerState {
        let Some(WorkflowOverlay::Picker(state)) = &app.workflow_overlay else {
            panic!("navigation dismissed the workflow picker");
        };
        state
    }

    let fixtures = root.join("workflows");
    std::fs::create_dir(&fixtures).unwrap();
    for i in 0..32 {
        std::fs::write(
            fixtures.join(format!("{i:02}.yaml")),
            format!("name: PagerDemo{i:02}\ncommand: echo {i}\n"),
        )
        .unwrap();
    }
    let bundled = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scripts/workflows");
    let state = WorkflowPickerState::load_from(app.sessions[app.active].id, &[fixtures, bundled]);
    assert!(state.match_count() > 32);
    let snapshot = state.snapshot_identity();
    let input_identity = state.widget_identity();
    app.workflow_overlay = Some(WorkflowOverlay::Picker(Box::new(state)));
    assert!(app.overlay_owns_editor_keys());
    let _ = app.update(Message::WorkflowPickerHelp(snapshot.wrapping_add(1)));
    assert!(!picker(app).filter_help);
    for (repeat, active) in [(false, true), (true, true), (false, false)] {
        let _ = app.update(named_press(Named::F1, Code::F1, Modifiers::NONE, repeat));
        assert_eq!(picker(app).filter_help, active);
    }
    for invalid in ["tag:", "has:bad", "tag:a\u{fffd}b"] {
        let _ = app.update(Message::WorkflowPickerInput(snapshot, invalid.into()));
        assert!(picker(app).query_error().is_some());
        let _ = app.update(named_press(
            Named::Enter,
            Code::Enter,
            Modifiers::NONE,
            false,
        ));
        assert!(picker(app).selected_workflow().is_none());
    }
    let _ = app.update(Message::WorkflowPickerInput(
        snapshot,
        "-has:args PagerDemo".into(),
    ));
    assert_eq!(picker(app).match_count(), 32);
    let query = "PagerDemo";
    let _ = app.update(Message::WorkflowPickerInput(snapshot, query.into()));
    assert_eq!(picker(app).match_count(), 32);
    let input = find_focus::picker_input(
        WORKFLOW_PICKER_INPUT_ID.clone(),
        query,
        text_input("", query).on_input(move |q| Message::WorkflowPickerInput(snapshot, q)),
        find_focus::PickerKeys::Workflows,
    );
    let keys = [
        (Named::PageDown, Code::PageDown, Modifiers::NONE, 15),
        (Named::ArrowUp, Code::ArrowUp, Modifiers::NONE, 14),
        (Named::ArrowDown, Code::ArrowDown, Modifiers::NONE, 15),
        (Named::PageDown, Code::PageDown, Modifiers::NONE, 30),
        (Named::PageUp, Code::PageUp, Modifiers::NONE, 15),
        (Named::End, Code::End, Modifiers::CTRL, 31),
        (Named::ArrowDown, Code::ArrowDown, Modifiers::NONE, 0),
        (Named::ArrowUp, Code::ArrowUp, Modifiers::NONE, 31),
        (Named::Home, Code::Home, Modifiers::CTRL, 0),
    ];
    let events = keys.map(
        |(named, code, mods, _)| match named_press(named, code, mods, false) {
            Message::Key(event, _) => event,
            _ => unreachable!(),
        },
    );
    let (direct, ordered) = focused_input_batch(input, events);
    assert!(direct.is_empty());
    assert_eq!(ordered.len(), keys.len());
    for (message, (_, _, _, expected)) in ordered.into_iter().zip(keys) {
        let _ = app.update(message);
        let state = picker(app);
        assert_eq!(state.query(), query);
        assert_eq!(state.selected(), expected);
        assert_eq!(
            state.filtered()[state.page_selection()].name,
            format!("PagerDemo{expected:02}")
        );
        assert!(Arc::ptr_eq(&input_identity, &state.widget_identity()));
    }

    // Returning to page one must not revive its previous Next button.
    let next = Message::WorkflowPickerPage(picker(app).page_identity(), true);
    let _ = app.update(next.clone());
    assert_eq!(picker(app).page_range(), 15..30);
    let previous = Message::WorkflowPickerPage(picker(app).page_identity(), false);
    let _ = app.update(previous);
    assert_eq!(picker(app).page_range(), 0..15);
    let _ = app.update(next);
    assert_eq!(picker(app).page_range(), 0..15);

    // A query change invalidates a queued click even on the same page.
    let stale = Message::WorkflowPickerPage(picker(app).page_identity(), true);
    let _ = app.update(Message::WorkflowPickerInput(snapshot, "Pager".into()));
    let _ = app.update(stale);
    assert_eq!(picker(app).selected(), 0);
    let _ = app.update(named_press(Named::End, Code::End, Modifiers::CTRL, false));
    assert_eq!(picker(app).selected(), picker(app).match_count() - 1);
    let _ = app.update(Message::WorkflowPickerInput(snapshot, query.into()));
    assert_eq!(picker(app).selected(), 0);
    assert_eq!(picker(app).query(), query);
    assert!(Arc::ptr_eq(&input_identity, &picker(app).widget_identity()));
    let _ = app.update(named_press(
        Named::Escape,
        Code::Escape,
        Modifiers::NONE,
        false,
    ));
    assert!(!app.overlay_owns_editor_keys());
}

fn publish_block_hits(app: &mut Frost) -> &BlockSearchState {
    let open = app.block_search.as_ref().expect("Block search opened");
    let identity = BlockSearchBuildIdentity {
        session_id: open.session_id,
        epoch: open.epoch,
    };
    // Same production cache builder and matcher completion reducers,
    // without spawning an executor for deterministic fixture results.
    // The discarded Tasks own their inputs, so retain this tiny fixture
    // cache explicitly for the second completion.
    let build = block_mode::build_block_search_cache(
        Frost::block_search_source_snapshot(&app.sessions[app.active]),
        block_mode::BLOCK_SEARCH_CACHE_MAX_BYTES,
    );
    let cache = build.zones.clone();
    let _ = app.update(Message::BlockSearchCacheBuilt(identity, Ok(build)));
    let open = app.block_search.as_ref().unwrap();
    assert!(open.matching);
    assert!(open.hits.is_empty(), "the worker has not published yet");
    let identity = BlockSearchBuildIdentity {
        session_id: open.session_id,
        epoch: open.epoch,
    };
    let intent = open.intent();
    let query = parsed_block_query(&intent.query).unwrap();
    let eligible = app.block_search_eligible(intent.filter, &query);
    let result = block_mode::browse_or_search_blocks(
        &cache,
        query.text,
        intent.options,
        intent.scope,
        |zone_id| eligible.contains(&zone_id),
        || true,
    );
    let _ = app.update(Message::BlockSearchMatched(
        identity,
        Ok(BlockSearchMatchBuild {
            cache,
            intent,
            eligible,
            result,
        }),
    ));
    let ready = app.block_search.as_ref().unwrap();
    assert!(!ready.busy());
    ready
}

fn finish_block_search(app: &mut Frost) -> block_mode::BlockSearchHit {
    let ready = publish_block_hits(app);
    assert_eq!(ready.hits.len(), 1, "one result for the needle block");
    ready.hits[0].clone()
}

fn context_toggle() -> Message {
    use keyboard::key::{Code, Named};
    named_press(Named::F2, Code::F2, keyboard::Modifiers::NONE, false)
}

fn check_block_navigation(app: &mut Frost) {
    use keyboard::{
        key::{Code, Named},
        Modifiers,
    };
    let _ = app.update(Message::BlockBrowse);
    let _ = app.update(Message::BlockSearchInput("check".into()));
    let ready = publish_block_hits(app);
    // Each of the three Bash runs matches its command and one output line.
    assert_eq!(ready.hits.len(), 6);
    let intent = ready.intent();
    let batch = Modifiers::CTRL | Modifiers::ALT;
    let _ = app.update(press_y(batch | Modifiers::SHIFT, false));
    assert_eq!(app.block_search.as_ref().unwrap().copy_feedback, None);
    let _ = app.update(release_y());
    let _ = app.update(press_y(batch, false));
    let copied = app.block_search.as_ref().unwrap();
    assert_eq!(copied.copy_feedback, Some(block_result::Feedback::Results));
    assert_eq!(copied.intent(), intent);
    assert!(copied.copy_key_claimed);
    let _ = app.update(release_y());
    assert!(app.overlay_owns_editor_keys());
    let _ = app.update(context_toggle());
    for (named, code, expected) in [
        (Named::ArrowDown, Code::ArrowDown, 2),
        (Named::End, Code::End, 5),
        (Named::ArrowUp, Code::ArrowUp, 2),
        (Named::Home, Code::Home, 0),
    ] {
        let _ = app.update(named_press(Named::F3, Code::F3, Modifiers::NONE, false));
        assert_eq!(
            app.block_search.as_ref().unwrap().copy_feedback,
            Some(block_result::Feedback::Context)
        );
        let _ = app.update(named_press(named, code, Modifiers::CTRL, false));
        let open = app.block_search.as_ref().unwrap();
        assert_eq!(open.selected, expected, "{named:?}");
        assert_eq!(open.intent(), intent);
        assert!(open.show_context);
        assert_eq!(open.copy_feedback, None);
    }

    // A direct End message would overtake the preceding ignored Down and
    // wrap to the first block instead of finishing on the last result.
    let input = find_focus::picker_input(
        BLOCK_SEARCH_INPUT_ID.clone(),
        &intent.query,
        text_input("", &intent.query).on_input(Message::BlockSearchInput),
        find_focus::PickerKeys::Blocks,
    );
    let events =
        [(Named::ArrowDown, Code::ArrowDown), (Named::End, Code::End)].map(|(named, code)| {
            match named_press(named, code, Modifiers::CTRL, false) {
                Message::Key(event, _) => event,
                _ => unreachable!(),
            }
        });
    let (direct, subscription) = focused_input_batch(input, events);
    assert!(direct.is_empty());
    assert_eq!(subscription.len(), 2);
    for (message, expected) in subscription.into_iter().zip([2, 5]) {
        let _ = app.update(message);
        let open = app.block_search.as_ref().unwrap();
        assert_eq!(open.selected, expected);
        assert_eq!(open.intent(), intent);
    }
    let _ = app.update(Message::BlockBrowse);
}

fn check_block_context_shortcuts(app: &mut Frost) {
    use keyboard::{
        key::{Code, Named},
        Modifiers,
    };
    let ready = app.block_search.as_ref().unwrap();
    let intent = ready.intent();
    let epoch = ready.epoch;
    assert!(!ready.show_context);
    // A hidden preview, a modified key or an auto-repeat must not copy.
    for (named, code, mods, repeat, visible) in [
        (Named::F3, Code::F3, Modifiers::NONE, false, false),
        (Named::F2, Code::F2, Modifiers::CTRL, false, false),
        (Named::F2, Code::F2, Modifiers::NONE, false, true),
        (Named::F2, Code::F2, Modifiers::NONE, true, true),
        (Named::F3, Code::F3, Modifiers::SHIFT, false, true),
        (Named::F3, Code::F3, Modifiers::NONE, true, true),
    ] {
        let _ = app.update(named_press(named, code, mods, repeat));
        let open = app.block_search.as_ref().unwrap();
        assert_eq!(
            open.show_context, visible,
            "{named:?} {mods:?} repeat={repeat}"
        );
        assert_eq!(open.copy_feedback, None);
        assert_eq!(open.intent(), intent);
        assert_eq!(open.epoch, epoch);
        assert!(!open.busy());
    }
    let _ = app.update(named_press(Named::F3, Code::F3, Modifiers::NONE, false));
    let copied = app.block_search.as_ref().unwrap();
    assert_eq!(copied.copy_feedback, Some(block_result::Feedback::Context));
    assert_eq!(copied.intent(), intent);
    assert_eq!(copied.epoch, epoch);
    let _ = app.update(context_toggle());
    let closed = app.block_search.as_ref().unwrap();
    assert!(!closed.show_context);
    assert_eq!(closed.copy_feedback, None);
}

fn check_block_query_recovery(app: &mut Frost) {
    use block_result::Feedback;
    use keyboard::{
        key::{Code, Named},
        Key, Modifiers,
    };
    let command = Modifiers::CTRL;
    let matched = command | Modifiers::SHIFT;

    let _ = app.update(Message::BlockBrowse);
    let _ = app.update(Message::BlockSearchInput("needle".into()));
    check_block_group_shortcut(app);
    // Even while the index is loading, invalid prefixes should be actionable
    // and must not trigger another rebuild on F5.
    let _ = app.update(Message::BlockSearchInput("@time:".into()));
    let _ = app.handle_block_search_key(&Key::Named(Named::F5), Modifiers::NONE, None, false);
    let loading = app.block_search.as_ref().unwrap();
    assert!(loading.loading && loading.query_error.is_some());
    assert!(!loading.manual_refresh_pending);
    let _ = app.update(Message::BlockSearchInput("@exit:0 needle".into()));
    let hit = finish_block_search(app);
    let valid = app.block_search.as_ref().unwrap().intent();
    // A rejected paste leaves the old text in the editor. Recomputing a
    // chip or receiving a queued click cannot turn that text into consent.
    for unsafe_query in ["@tree:/wo\nrk", "@exit:1\t2", "@exit:1\u{fffd}2"] {
        let _ = app.update(Message::BlockSearchInput(unsafe_query.into()));
        let _ = app.update(Message::BlockSearchSetFilter(valid.filter));
        let _ = app.update(Message::BlockSearchAccept(hit.clone()));
        let open = app.block_search.as_ref().expect("rejected edit stays open");
        assert!(open.query_error.is_some());
        assert!(!open.busy());
        assert_eq!(open.intent(), valid);
        let _ = app.update(Message::BlockSearchInput(valid.query.clone()));
        assert!(app.block_search.as_ref().unwrap().query_error.is_none());
    }
    let failures = parsed_block_query("@exit:1 needle").unwrap();
    assert!(!app
        .block_search_eligible(valid.filter, &failures)
        .contains(&hit.zone_id));

    for (mods, repeat, visible) in [
        (Modifiers::NONE, false, true),
        (Modifiers::NONE, true, true),
        (Modifiers::CTRL, false, true),
        (Modifiers::NONE, false, false),
    ] {
        let _ = app.handle_block_search_key(&Key::Named(Named::F1), mods, None, repeat);
        let open = app.block_search.as_ref().unwrap();
        assert_eq!(open.show_query_help, visible);
        assert_eq!(open.intent(), valid);
        assert!(!open.busy());
    }

    // The fixture drops clipboard tasks, so verify the reducer's chosen
    // payload and the physical key lifetime without a window system.
    assert!(!hit.is_output_line);
    check_block_context_shortcuts(app);
    let expand = app.block_search.as_ref().unwrap().context_toggle();
    let _ = app.update(Message::BlockSearchToggleContext(expand));
    assert!(app.block_search.as_ref().unwrap().show_context);
    let _ = app.update(press_y(command, false));
    // Two clicks from the same rendered button must not undo one another
    // or dismiss feedback from a newer action.
    let _ = app.update(Message::BlockSearchToggleContext(expand));
    let copied = app.block_search.as_ref().unwrap();
    assert!(copied.show_context);
    assert_eq!(copied.copy_feedback, Some(Feedback::Command));
    assert!(copied.copy_key_claimed);
    let _ = app.update(press_y(matched, true));
    // A text widget can report plain y after Ctrl is released before Y.
    let _ = app.update(Message::BlockSearchInput(format!("{}y", valid.query)));
    let held = app.block_search.as_ref().unwrap();
    assert_eq!(held.intent(), valid);
    assert_eq!(held.copy_feedback, Some(Feedback::Command));
    let _ = app.update(release_y());
    let _ = app.update(press_y(matched, true));
    let released = app.block_search.as_ref().unwrap();
    assert!(!released.copy_key_claimed);
    assert_eq!(released.copy_feedback, Some(Feedback::Command));
    let _ = app.update(press_y(matched, false));
    let copied = app.block_search.as_ref().unwrap();
    assert_eq!(copied.copy_feedback, Some(Feedback::Match));
    assert_eq!(copied.intent(), valid);
    assert!(!copied.busy());

    // Blur releases the latch even when the window misses Y-up. Ignore a
    // queued button click and any late keys without changing feedback.
    let collapse = copied.context_toggle();
    let _ = app.update(Message::Focus(false));
    let feedback = app.block_search.as_ref().unwrap().copy_feedback;
    let _ = app.update(Message::BlockSearchToggleContext(collapse));
    assert!(app.block_search.as_ref().unwrap().show_context);
    assert_eq!(app.block_search.as_ref().unwrap().copy_feedback, feedback);
    let _ = app.update(context_toggle());
    let _ = app.update(named_press(Named::F3, Code::F3, Modifiers::NONE, false));
    let _ = app.update(press_y(command, false));
    let blurred = app.block_search.as_ref().unwrap();
    assert!(blurred.show_context);
    assert!(!blurred.copy_key_claimed);
    assert_eq!(blurred.copy_feedback, feedback);
    let _ = app.update(release_y());
    for key in [Named::Enter, Named::Backspace, Named::Tab, Named::Escape] {
        assert!(app
            .handle_block_search_key(&Key::Named(key), Modifiers::NONE, None, false)
            .is_some());
        let open = app
            .block_search
            .as_ref()
            .expect("blur keeps the picker open");
        assert_eq!(open.intent(), valid);
        assert!(!open.busy());
    }
    let _ = app.update(Message::Focus(true));

    // An invalid prefix blocks queued activation. Escape must remember the
    // last matched intent even though the edit remains visible until close.
    let _ = app.update(Message::BlockSearchInput("@time:".into()));
    let _ = app.update(named_press(Named::F3, Code::F3, Modifiers::NONE, false));
    let _ = app.update(press_y(command, false));
    let _ = app.update(release_y());
    let _ = app.update(Message::BlockSearchAccept(hit.clone()));
    let invalid = app.block_search.as_ref().unwrap();
    assert_eq!(invalid.copy_feedback, None);
    assert_eq!(invalid.query, "@time:");
    assert!(invalid.query_error.is_some());
    assert!(!invalid.busy());
    assert!(app.block_search_job.is_none());
    let _ = app.handle_block_search_key(&Key::Named(Named::Escape), Modifiers::NONE, None, false);
    assert!(app.block_search.is_none());
    let _ = app.update(Message::BlockBrowse);
    let reopened = app.block_search.as_ref().unwrap();
    assert_eq!(reopened.intent(), valid);
    assert!(!reopened.show_context);
    assert!(reopened.hits.is_empty());
    assert!(reopened.query_error.is_none());
    let restored = finish_block_search(app);
    assert_eq!(restored, hit);
    // The same session, query and hit can all recur in a new picker.
    // Only its own button may expand context.
    let _ = app.update(Message::BlockSearchToggleContext(expand));
    let reopened = app.block_search.as_ref().unwrap();
    assert!(!reopened.show_context);
    let fresh = reopened.context_toggle();
    let _ = app.update(Message::BlockSearchToggleContext(fresh));
    let expanded = app.block_search.as_ref().unwrap();
    assert!(expanded.show_context);
    let collapse = expanded.context_toggle();
    let _ = app.update(Message::BlockSearchToggleContext(collapse));
    assert!(!app.block_search.as_ref().unwrap().show_context);

    // Correcting the prefix in place can reuse the last valid cache.
    let _ = app.update(Message::BlockSearchInput("@time:".into()));
    let _ = app.update(Message::BlockSearchInput(valid.query));
    let _ = app.update(Message::BlockSearchAccept(restored));
    assert!(app.block_search.is_none());
}

fn check_block_group_shortcut(app: &mut Frost) {
    use keyboard::{
        key::{Code, Physical},
        Key, Location, Modifiers,
    };
    let ctrl = Modifiers::CTRL;
    assert!(!app.block_search.as_ref().unwrap().one_per_block);
    for (modifiers, repeat, grouped) in [
        (Modifiers::ALT, false, false),
        (ctrl | Modifiers::SHIFT, false, false),
        (ctrl | Modifiers::ALT, false, false),
        (ctrl | Modifiers::LOGO, false, false),
        (ctrl, false, true),
        (ctrl, true, true),
        (ctrl, false, false),
        (ctrl, true, false),
        (ctrl, false, true),
    ] {
        let _ = app.update(Message::Key(
            keyboard::Event::KeyPressed {
                key: Key::Character("g".into()),
                modified_key: Key::Character("g".into()),
                physical_key: Physical::Code(Code::KeyG),
                location: Location::Standard,
                modifiers,
                text: None,
                repeat,
            },
            None,
        ));
        let open = app.block_search.as_ref().expect("picker stayed open");
        assert_eq!(open.one_per_block, grouped, "{modifiers:?} repeat={repeat}");
        assert_eq!(open.query, "needle");
    }
}

fn check_recent_tabs(app: &mut Frost) {
    use keyboard::{
        key::{Code, Physical},
        Key, Location, Modifiers,
    };
    let chord = Modifiers::CTRL | Modifiers::ALT;
    let press = |repeat, modifiers| {
        Message::Key(
            keyboard::Event::KeyPressed {
                key: Key::Character("p".into()),
                modified_key: Key::Character("p".into()),
                physical_key: Physical::Code(Code::KeyP),
                location: Location::Standard,
                modifiers,
                text: None,
                repeat,
            },
            None,
        )
    };
    let release = || {
        Message::Key(
            keyboard::Event::KeyReleased {
                key: Key::Character("p".into()),
                modified_key: Key::Character("p".into()),
                physical_key: Physical::Code(Code::KeyP),
                location: Location::Standard,
                modifiers: Modifiers::NONE,
            },
            None,
        )
    };
    // The duplicate was inserted next to its source, while the previous
    // tab was a different shell. Reordering must not retarget the shortcut.
    let duplicate = app.tabs[app.active_tab].id;
    let previous = app.tabs[2].id;
    let previous_session = app.sessions[app.tabs[2].focus].id;
    let duplicate_session = app.sessions[app.active].id;
    app.reorder_tab(2, 0);
    let _ = app.update(press(false, chord));
    assert_eq!(app.tabs[app.active_tab].id, previous);
    assert_eq!(app.sessions[app.active].id, previous_session);
    for modifiers in [chord, Modifiers::CTRL, Modifiers::NONE] {
        let _ = app.update(press(true, modifiers));
        assert_eq!(app.tabs[app.active_tab].id, previous);
    }
    assert_eq!(app.tabs[app.active_tab].id, previous);
    let _ = app.update(release());
    app.reorder_tab(0, 2);
    let _ = app.update(press(false, chord));
    let _ = app.update(release());
    assert_eq!(app.tabs[app.active_tab].id, duplicate);
    assert_eq!(app.sessions[app.active].id, duplicate_session);
    assert_eq!(app.recent_tab_ids.len(), 3);
    let visits = app.recent_tab_ids.clone();
    let _ = app.update(Message::TabDragStart(previous));
    app.activate_tab(0);
    let _ = app.update(Message::TabDragLeavePaneArea);
    assert_eq!(app.recent_tab_ids, visits);
    app.tab_drag_moved = true;
    let _ = app.update(Message::TabDragEnd(previous));
    assert_eq!(app.tabs[app.active_tab].id, duplicate);
    assert_eq!(app.recent_tab_ids, visits);
}

fn check_tab_menu_retirement(app: &mut Frost) {
    // Let the actual shell exit while its rename field owns the keyboard.
    let index = app.active;
    let gone = app.tabs[app.active_tab].id;
    let survivor = app.tabs[0].id;
    wait_prompt(app, index);
    let _ = app.update(Message::TabMenuOpen(gone, iced::Point::ORIGIN));
    let _ = app.update(Message::TabRenameStart(gone));
    assert!(app.tab_rename.is_some());
    send(app, index, b"exit\r");
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.tab_index_by_id(gone).is_some() {
        pump(app);
        assert!(Instant::now() < deadline, "duplicate shell did not exit");
    }
    assert!(app.tab_menu.is_none());
    assert!(app.tab_rename.is_none());
    assert!(!app.recent_tab_ids.contains(&gone));

    // Late events from the closed editor cannot mutate the new draft.
    app.tabs[0].title = Some("项目".into());
    let _ = app.update(Message::TabMenuOpen(survivor, iced::Point::ORIGIN));
    let _ = app.update(Message::TabRenameStart(survivor));
    let _ = app.update(Message::TabRenameInput(gone, "stale".into()));
    let _ = app.update(Message::TabRenameSubmit(gone));
    let _ = app.update(Message::TabMenuClose(gone));
    let _ = app.update(Message::TabMenuAction(gone, TabMenuAction::NewTab));
    assert_eq!(app.tabs.len(), 2);
    let target = app.tab_menu.expect("the surviving menu stays open");
    assert_eq!(target.tab, survivor);
    assert_eq!(target.session, app.sessions[app.tabs[0].focus].id);
    assert_eq!(app.tab_rename, Some((survivor, "项目".into())));
    let _ = app.update(Message::TabRenameInput(survivor, "discard".into()));
    let _ = app.update(Message::TabMenuClose(survivor));
    assert_eq!(app.tabs[0].title.as_deref(), Some("项目"));
    let _ = app.update(Message::TabMenuOpen(survivor, iced::Point::ORIGIN));
    let _ = app.update(Message::TabRenameStart(survivor));
    let _ = app.update(Message::TabRenameInput(survivor, String::new()));
    let _ = app.update(Message::TabRenameSubmit(survivor));
    assert_eq!(app.tabs[0].title, None);
    assert_eq!(app.tab_label(0), "Private");
    assert_eq!(app.tabs[0].presentation, Some(config::TerminalMode::Shell));
}

fn check_pane_switcher(app: &mut Frost, root: &Path, first: &(usize, String)) {
    let second = snapshot(app, 1, root);
    let tab = app.tabs[0].id;
    let pane = tab_filter::Target {
        tab_id: tab,
        session_id: Some(app.sessions[1].id),
    };
    app.toggle_pane_zoom();
    let state = TabSwitcherState::default();
    let opening = Arc::clone(&state.identity);
    app.tab_switcher = Some(state);
    let edit = |q: &str| Message::TabSwitcherInput(opening.clone(), q.into());

    // Neither a click from tab mode nor one on a formerly matching pane
    // may dismiss a newer, more specific selection.
    let previous_task = Some(jterm_core::agent_task::TaskId::new());
    app.agent_sessions.workspace_task = previous_task;
    app.agent_sessions.workspace_pending = true;
    let _ = app.update(edit("#1.1"));
    for stale in [tab_filter::Target::tab(tab), pane] {
        let _ = app.update(Message::TabSwitcherJump(opening.clone(), stale));
        assert!(app.tab_switcher.is_some());
        assert_eq!(app.active, 0);
        assert_eq!(app.agent_sessions.workspace_task, previous_task);
        assert!(app.agent_sessions.workspace_pending);
    }
    let _ = app.update(edit("状态：放大 #1.2"));
    let _ = app.update(Message::TabSwitcherJump(opening.clone(), pane));
    assert!(app.tab_switcher.is_none());
    assert!(app.pane_zoomed());
    assert!(app.agent_sessions.workspace_task.is_none());
    assert!(!app.agent_sessions.workspace_pending);
    assert_eq!(app.active, 1);
    assert_eq!(app.tabs[0].focus, 1);

    let _ = app.open_command_palette();
    app.palette.set_query("切换窗格");
    let action = app.palette.selected_action();
    let _ = app.finish_command_palette(action);
    assert_eq!(app.tab_switcher.as_ref().unwrap().query, "pane:");
    let _ = app.handle_tab_switcher_key(
        &keyboard::Key::Named(keyboard::key::Named::Enter),
        keyboard::Modifiers::NONE,
        None,
    );
    assert!(app.tab_switcher.is_none());
    assert!(app.pane_zoomed());
    assert_eq!(app.active, 0);
    app.toggle_pane_zoom();
    assert_eq!(&snapshot(app, 0, root), first);
    assert_eq!(snapshot(app, 1, root), second);
}

fn check_tab_switcher(app: &mut Frost) {
    use keyboard::{
        key::{Code, Named, Physical},
        Key, Location, Modifiers,
    };
    let press = |key: Key, code, modifiers, repeat| {
        Message::Key(
            keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                physical_key: Physical::Code(code),
                location: Location::Standard,
                modifiers,
                text: None,
                repeat,
            },
            None,
        )
    };
    let toggle = |repeat| {
        press(
            Key::Character("l".into()),
            Code::KeyL,
            Modifiers::CTRL | Modifiers::SHIFT,
            repeat,
        )
    };
    let enter = |repeat| {
        press(
            Key::Named(Named::Enter),
            Code::Enter,
            Modifiers::NONE,
            repeat,
        )
    };
    let release = || {
        Message::Key(
            keyboard::Event::KeyReleased {
                key: Key::Named(Named::Enter),
                modified_key: Key::Named(Named::Enter),
                physical_key: Physical::Code(Code::Enter),
                location: Location::Standard,
                modifiers: Modifiers::NONE,
            },
            None,
        )
    };

    // A native editor can finish opening after a terminal picker. Keep
    // queued editor events out of the picker and release focus on dismissal.
    let _ = app.open_command_palette();
    assert!(app.overlay_owns_editor_keys());
    let _ = app.finish_command_palette(None);
    assert!(!app.overlay_owns_editor_keys());
    let id = tab_filter::Target::tab(app.tabs[0].id);
    let _ = app.update(toggle(false));
    assert!(app.overlay_owns_editor_keys());
    let old = Arc::clone(&app.tab_switcher.as_ref().unwrap().identity);
    let _ = app.update(toggle(true));
    assert!(app.tab_switcher.is_some());
    let _ = app.update(toggle(false));
    let _ = app.update(toggle(true));
    assert!(app.tab_switcher.is_none());
    let _ = app.update(toggle(false));
    let opening = Arc::clone(&app.tab_switcher.as_ref().unwrap().identity);
    let _ = app.update(Message::TabSwitcherInput(old.clone(), "stale".into()));
    let _ = app.update(Message::TabSwitcherJump(old.clone(), id));
    let _ = app.update(Message::TabSwitcherClose(old));
    assert!(app.tab_switcher.as_ref().unwrap().query.is_empty());

    let saved_title = app.tabs[0].title.replace("Sensitive project".into());
    app.tabs[0].private_title = true;
    for query in ["#2", "is:private Sensitive", "is:unknown", "-is:private #1"] {
        let _ = app.update(Message::TabSwitcherInput(opening.clone(), query.into()));
        let _ = app.update(Message::TabSwitcherJump(opening.clone(), id));
        assert_eq!(app.tab_switcher.as_ref().unwrap().query, query);
    }
    let _ = app.update(Message::TabSwitcherInput(
        opening.clone(),
        "Sensitive".into(),
    ));
    let _ = app.update(Message::TabSwitcherJump(opening.clone(), id));
    let _ = app.update(enter(false));
    let _ = app.update(release());
    assert_eq!(app.tab_switcher.as_ref().unwrap().query, "Sensitive");
    let _ = app.update(Message::TabSwitcherInput(
        opening,
        "#1 is:private Private".into(),
    ));
    let _ = app.update(enter(false));
    assert!(app.tab_switcher.is_none());
    assert_ne!(app.prompt_recall_enter_latch.owned, 0);
    let _ = app.update(enter(true));
    let _ = app.update(release());
    assert_eq!(app.prompt_recall_enter_latch.owned, 0);
    assert!(!app.overlay_owns_editor_keys());
    app.tabs[0].private_title = false;
    app.tabs[0].title = saved_title;
}

// Run the native Task mapping without opening a desktop clipboard. Only the
// delivery order is artificial. Both panes and their readline buffers are real.
fn check_paste_order(app: &mut Frost, root: &Path, original: &(usize, String)) {
    let reply = |app: &mut Frost, text: Option<&str>| {
        use iced::futures::{executor::block_on, StreamExt};
        use iced_winit::runtime::{task, Action};
        let task = app.sessions[app.active].request_paste(
            Task::done(text.map(|s| crate::paste_order::Payload::Text(s.to_owned()))),
            &app.keyboard_reports,
        );
        let mut actions = task::into_stream(task).unwrap();
        let Some(Action::Output(message)) = block_on(actions.next()) else {
            panic!("missing paste completion");
        };
        message
    };

    let stale = reply(app, Some("old"));
    send(app, 0, b"\r");
    app.focus_prev_pane();
    app.sync_terminal_focus_owner();
    assert_eq!(app.active, 1);
    let first = reply(app, Some("A"));
    send(app, 1, b"x");
    let second = reply(app, Some("B"));
    send(app, 1, b"z");
    drop(app.update(second));
    drop(app.update(first));
    assert_eq!(snapshot(app, 1, root), (4, "AxBz".to_owned()));

    app.focus_prev_pane();
    app.sync_terminal_focus_owner();
    assert_eq!(app.active, 0);
    for rejected in [None, Some("unsafe\u{202e}")] {
        let result = reply(app, rejected);
        send(app, 0, b"X\r");
        drop(app.update(stale.clone()));
        drop(app.update(result));
        assert_eq!(&snapshot(app, 0, root), original);
    }
}

fn send(app: &mut Frost, index: usize, bytes: &[u8]) {
    assert!(app.sessions[index].write_pty(bytes));
}

fn pump(app: &mut Frost) {
    // The Iced subscription is absent in the fixture. Consume the same actor
    // events and preserve their source metadata at the real reducer boundary.
    let messages: Vec<_> = app
        .sessions
        .iter()
        .flat_map(|session| {
            let slots = Arc::new(tokio::sync::Semaphore::new(PTY_OUTPUT_IN_FLIGHT));
            session
                .pty
                .events()
                .try_iter()
                .take(PTY_OUTPUT_IN_FLIGHT)
                .map(move |event| {
                    let slot = Arc::clone(&slots).try_acquire_owned().unwrap();
                    pty_event_message(session.id, session.master_fd, event, slot)
                })
        })
        .collect();
    for message in messages {
        let _ = app.update(message);
    }
}

fn wait_prompt(app: &mut Frost, index: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        pump(app);
        let terminal = &app.sessions[index].terminal;
        if terminal.command_zones.len() >= 4 && terminal.live_prompt_row().is_some() {
            return;
        }
        assert!(Instant::now() < deadline, "Bash OSC prompt did not arrive");
    }
}

fn snapshot(app: &mut Frost, index: usize, root: &Path) -> (usize, String) {
    let report = root.join(app.sessions[index].child_pid.to_string());
    let _ = std::fs::remove_file(&report);
    send(app, index, b"\x18\x04");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        pump(app);
        if let Ok(value) = std::fs::read_to_string(&report) {
            let (point, line) = value
                .trim_end_matches('\n')
                .split_once('\n')
                .unwrap_or_else(|| (value.trim(), ""));
            return (
                point.parse().expect("readline cursor position"),
                line.to_owned(),
            );
        }
        assert!(
            Instant::now() < deadline,
            "readline snapshot binding did not run"
        );
    }
}

// Match Iced's single-frame order: the old widget sees every event first.
// Its messages are reduced before the WindowKey subscription sees Ignored keys.
fn focused_input_batch(
    input: iced::Element<'_, Message, iced::Theme, crate::test_renderer::HeadlessRenderer>,
    events: impl IntoIterator<Item = keyboard::Event>,
) -> (Vec<Message>, Vec<Message>) {
    input_batch_focusing_at(input, 0, events)
}

fn input_batch_focusing_at(
    mut input: iced::Element<'_, Message, iced::Theme, crate::test_renderer::HeadlessRenderer>,
    focus_before: usize,
    events: impl IntoIterator<Item = keyboard::Event>,
) -> (Vec<Message>, Vec<Message>) {
    use crate::test_renderer::{software_renderer, InputState};
    use iced::advanced::{layout, mouse, widget::Tree, Layout, Shell};
    let window = iced::window::Id::unique();
    let renderer = software_renderer();
    let mut tree = Tree::new(input.as_widget());
    let viewport = iced::Rectangle::with_size(iced::Size::new(320.0, 48.0));
    let node = input.as_widget_mut().layout(
        &mut tree,
        &renderer,
        &layout::Limits::new(iced::Size::ZERO, viewport.size()),
    );
    let mut direct = Vec::new();
    let mut subscription = Vec::new();
    for (index, event) in events.into_iter().enumerate() {
        if index == focus_before {
            tree.children[0].state.downcast_mut::<InputState>().focus();
        }
        let mut shell = Shell::new(&mut direct);
        input.as_widget_mut().update(
            &mut tree,
            &iced::Event::Keyboard(event.clone()),
            Layout::new(&node),
            mouse::Cursor::Unavailable,
            &renderer,
            &mut iced::advanced::clipboard::Null,
            &mut shell,
            &viewport,
        );
        if !shell.is_event_captured() {
            subscription.push(Message::WindowKey(window, event, None));
        }
    }
    (direct, subscription)
}

#[test]
fn history_copy_follows_queued_navigation_and_holds_only_the_copy_key() {
    use keyboard::{
        key::{Code, Named},
        Event, Modifiers,
    };
    let key = |message| match message {
        Message::Key(event, _) => event,
        _ => unreachable!(),
    };
    let typed_y = |repeat| {
        let mut event = key(press_y(Modifiers::NONE, repeat));
        if let Event::KeyPressed { text, .. } = &mut event {
            *text = Some("y".into());
        }
        event
    };
    let input = || {
        find_focus::picker_input(
            HISTORY_PICKER_INPUT_ID.clone(),
            "",
            text_input("", "").on_input(Message::HistoryPickerInput),
            find_focus::PickerKeys::History,
        )
    };
    for mods in [
        Modifiers::CTRL,
        Modifiers::CTRL | Modifiers::SHIFT,
        Modifiers::CTRL | Modifiers::ALT,
    ] {
        let next = key(named_press(
            Named::ArrowDown,
            Code::ArrowDown,
            Modifiers::NONE,
            false,
        ));
        let copy = key(press_y(mods, false));
        let (direct, ordered) = focused_input_batch(
            input(),
            [
                next.clone(),
                copy.clone(),
                key(press_y(mods, true)),
                typed_y(true),
            ],
        );
        assert!(
            direct.is_empty(),
            "no editor message can overtake navigation"
        );
        assert!(matches!(&ordered[..], [
            Message::WindowKey(_, first, _), Message::WindowKey(_, second, _)
        ] if *first == next && *second == copy));

        // A window shortcut can refocus an inactive editor before the
        // first bare Y repeat. Only the fresh press after Y-up may type.
        let (direct, ordered) = input_batch_focusing_at(
            input(),
            1,
            [
                copy.clone(),
                typed_y(true),
                key(release_y()),
                typed_y(false),
            ],
        );
        assert!(matches!(&ordered[..], [
            Message::WindowKey(_, first, _), Message::WindowKey(_, Event::KeyReleased { .. }, _)
        ] if *first == copy));
        assert!(matches!(&direct[..], [Message::HistoryPickerInput(q)] if q == "y"));

        let (direct, _) = focused_input_batch(input(), [copy, key(release_y()), typed_y(false)]);
        assert!(matches!(&direct[..], [Message::HistoryPickerInput(q)] if q == "y"));
    }
}

fn check_tab_switcher_batch(app: &mut Frost, root: &Path) {
    use keyboard::{
        key::{Code, Named, Physical},
        Key, Location, Modifiers,
    };
    let press = |key: Key, code, text, modifiers| keyboard::Event::KeyPressed {
        key: key.clone(),
        modified_key: key,
        physical_key: Physical::Code(code),
        location: Location::Standard,
        modifiers,
        text,
        repeat: false,
    };
    let letter = |ch: char| {
        let value = ch.to_string();
        press(
            Key::Character(value.as_str().into()),
            Code::KeyX,
            Some(value.into()),
            Modifiers::NONE,
        )
    };
    app.activate_tab(0);
    app.tabs[1].title = Some("original".into());
    let source = snapshot(app, 0, root);
    let before = snapshot(app, 1, root);
    for (query, accepted) in [("zxqx", false), ("orig", true)] {
        let state = TabSwitcherState::default();
        let opening = Arc::clone(&state.identity);
        let input = find_focus::switcher_input(
            TAB_SWITCHER_INPUT_ID.clone(),
            "",
            text_input("", "")
                .on_input(move |value| Message::TabSwitcherInput(opening.clone(), value)),
            state.keys.clone(),
        );
        app.tab_switcher = Some(state);
        let suffix = "mark confirmed";
        let events = query
            .chars()
            .map(letter)
            .chain([
                press(Key::Named(Named::Enter), Code::Enter, None, Modifiers::NONE),
                keyboard::Event::KeyReleased {
                    key: Key::Named(Named::Enter),
                    modified_key: Key::Named(Named::Enter),
                    physical_key: Physical::Code(Code::Enter),
                    location: Location::Standard,
                    modifiers: Modifiers::NONE,
                },
            ])
            .chain(suffix.chars().map(letter));
        let (mut direct, subscription) = focused_input_batch(input, events);
        assert_eq!(direct.len(), query.len());
        // A queued click or dismissal must not send the still-unhandled
        // Return to a terminal, even if the old row is a valid target.
        let opening = app.tab_switcher.as_ref().unwrap().identity.clone();
        direct.push(Message::TabSwitcherJump(
            opening.clone(),
            tab_filter::Target::tab(app.tabs[1].id),
        ));
        direct.push(Message::TabSwitcherClose(opening));
        for message in direct.into_iter().chain(subscription) {
            let _ = app.update(message);
        }
        assert_eq!(snapshot(app, 0, root), source);
        if accepted {
            assert!(app.tab_switcher.is_none());
            assert_eq!(app.active_tab, 1);
            let mut expected = before.clone();
            expected.1.insert_str(expected.0, suffix);
            expected.0 += suffix.len();
            assert_eq!(snapshot(app, 1, root), expected);
        } else {
            let state = app.tab_switcher.as_ref().unwrap();
            assert_eq!(state.query, format!("{query}{suffix}"));
            assert!(!state.keys.pending());
            assert_eq!(snapshot(app, 1, root), before);
        }
    }

    // A jump into another tab must target the requested pane directly,
    // even if the tab previously showed only a different, zoomed pane.
    let _ = app.dispatch_command(keybindings::Command::TerminalSplitVertical);
    assert_eq!(app.tabs[1].sessions().len(), 2);
    let destination = app.tabs[1].sessions()[0];
    assert_ne!(app.active, destination);
    let draft = snapshot(app, destination, root);
    app.toggle_pane_zoom();
    app.activate_tab(0);
    let mut state = TabSwitcherState::default();
    state.set_query("#2.1");
    app.tab_switcher = Some(state);
    let _ = app.handle_tab_switcher_key(&Key::Named(Named::Enter), Modifiers::NONE, None);
    assert!(app.tab_switcher.is_none());
    assert_eq!((app.active_tab, app.active), (1, destination));
    assert!(app.pane_zoomed());
    assert_eq!(snapshot(app, destination, root), draft);
}
