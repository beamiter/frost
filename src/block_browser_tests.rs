//! Browser request ownership, filter semantics, and real-terminal folding.
use super::*;

fn hit(id: u64) -> block_mode::BlockSearchHit {
    block_mode::BlockSearchHit {
        zone_id: id,
        line_no: 0,
        is_output_line: false,
        line_text: "command".into(),
        source_bytes: 0..7,
        matched_bytes: None,
        preview_match: None,
        command_preview: "command".into(),
        match_span: None,
    }
}

fn pending_match() -> (
    BlockSearchState,
    BlockSearchBuildIdentity,
    BlockSearchMatchBuild,
) {
    let identity = BlockSearchBuildIdentity {
        session_id: 7,
        epoch: 12,
    };
    let state = BlockSearchState {
        session_id: identity.session_id,
        epoch: identity.epoch,
        matching: true,
        query: "needle".into(),
        hits: vec![hit(99)],
        zone_version: BlockSearchZoneVersion {
            len: 1,
            oldest: Some(1),
            newest: Some(1),
        },
        ..Default::default()
    };
    let build = BlockSearchMatchBuild {
        cache: vec![block_mode::CachedBlockSearchZone::new(
            1,
            Some("needle"),
            Some("output".into()),
        )],
        intent: state.intent(),
        eligible: [1].into_iter().collect(),
        result: Some(Ok(block_mode::BlockSearchResults {
            hits: vec![hit(1)],
            capped: false,
        })),
    };
    (state, identity, build)
}

#[test]
fn match_worker_returns_the_owned_cache_and_enables_only_current_results() {
    let (mut state, identity, build) = pending_match();
    let cache_address = build.cache.as_ptr();
    let eligible = build.eligible.clone();
    assert!(!state.accepts_hit(&hit(99), identity.session_id, state.zone_version));
    assert!(state.install_match(identity, build, state.zone_version, &eligible));
    assert_eq!(
        state.cache.as_ptr(),
        cache_address,
        "matching must move, never clone, the index"
    );
    assert_eq!(state.hits, [hit(1)]);
    assert!(!state.busy());
    assert!(state.accepts_hit(&hit(1), identity.session_id, state.zone_version));
    assert_eq!(state.matched_intent, Some(state.intent()));
}

#[test]
fn superseded_query_and_changed_filter_membership_request_only_the_latest_pass() {
    for changed in ["query", "filter", "group", "membership", "cancelled"] {
        let (mut state, identity, mut build) = pending_match();
        let mut eligible = build.eligible.clone();
        match changed {
            "query" => state.query = "latest".into(),
            "filter" => state.filter = BlockSearchFilter::Success,
            "group" => state.one_per_block = true,
            "membership" => {
                eligible.clear();
            }
            "cancelled" => build.result = None,
            _ => unreachable!(),
        }
        assert!(
            !state.install_match(identity, build, state.zone_version, &eligible),
            "{changed}"
        );
        assert_eq!(state.cache.len(), 1);
        assert_eq!(
            state.hits,
            [hit(99)],
            "stale results must not replace the visible list"
        );
        assert!(state.match_pending && state.busy());
        assert!(!state.matching);
    }
}

#[test]
fn changed_prefix_supersedes_a_worker_even_with_the_same_text_and_eligible_ids() {
    let (mut state, identity, mut build) = pending_match();
    state.query = "@id:1 needle".into();
    build.intent = state.intent();
    let eligible = build.eligible.clone();
    assert!(state.apply_query_input("@id:1..1 needle".into()));
    for raw in [&build.intent.query, &state.query] {
        let parsed = parsed_block_query(raw).unwrap();
        assert_eq!(parsed.text, "needle");
        assert!(parsed.matches(1, None, None, None));
    }
    assert!(!state.install_match(identity, build, state.zone_version, &eligible));
    assert_eq!(state.hits, [hit(99)]);
    assert!(state.match_pending && !state.matching);
    assert!(!state.accepts_hit(&hit(99), identity.session_id, state.zone_version));
}

#[test]
fn raw_query_is_validated_before_trimming_or_stripping_metadata() {
    use block_mode::BlockSearchQueryError::{TooLong, Unsafe};

    let prefix = "@id:0 ";
    let suffix = format!("{}界", "x".repeat(4096 - prefix.len() - "界".len()));
    let exact = format!("{prefix}{suffix}");
    assert_eq!(exact.len(), 4096);
    assert_eq!(parsed_block_query(&exact).unwrap().text, suffix);
    for raw in [
        format!("{exact} "),
        format!("{exact}x"),
        format!("{prefix}{}", " ".repeat(4096)),
    ] {
        assert_eq!(parsed_block_query(&raw).unwrap_err(), TooLong.to_string());
    }
    for raw in [
        "\u{202e}@id:0 needle",
        "@cwd:/work\u{fffd} needle",
        "@exit:1\u{00a0}needle",
        "@time:1s @@id:\u{202e}1",
    ] {
        assert_eq!(parsed_block_query(raw).unwrap_err(), Unsafe.to_string());
    }
}

#[test]
fn metadata_changes_refresh_settled_filters_without_acknowledging_input_errors() {
    for (filter, old, new) in [
        (
            BlockSearchFilter::Slow,
            BlockSearchFilterContext::Slow(1_000),
            BlockSearchFilterContext::Slow(10_000),
        ),
        (
            BlockSearchFilter::Unread,
            BlockSearchFilterContext::Unread(Some(2)),
            BlockSearchFilterContext::Unread(Some(4)),
        ),
    ] {
        let mut state = BlockSearchState {
            filter,
            filter_context: Some(old),
            hits: vec![hit(3)],
            copy_feedback: Some(block_result::Feedback::Command),
            ..Default::default()
        };
        state.observe_filter_context(old);
        assert!(!state.busy(), "ordinary redraws must stay free");
        assert_eq!(state.copy_feedback, Some(block_result::Feedback::Command));
        state.observe_filter_context(new);
        assert!(state.copy_feedback.is_none());
        assert!(state.match_pending);
        assert!(!state.accepts_hit(&hit(3), state.session_id, state.zone_version));
        assert_eq!(
            state.match_anchor.as_ref().map(|anchor| &anchor.hit),
            Some(&hit(3))
        );
        let anchor = state.match_anchor.clone();
        state.observe_filter_context(new);
        assert_eq!(
            state.match_anchor, anchor,
            "repeat metadata updates coalesce"
        );

        state.query_error = Some("rejected input".into());
        state.match_pending = false;
        state.observe_filter_context(old);
        assert!(!state.match_pending);
        assert_eq!(state.query_error.as_deref(), Some("rejected input"));
        assert!(!state.accepts_hit(&hit(3), state.session_id, state.zone_version));
    }
    assert_eq!(
        BlockSearchFilter::All.context(Some(4), 10_000),
        BlockSearchFilter::All.context(None, 1_000),
        "irrelevant metadata must not invalidate an All result set"
    );
    assert_eq!(
        BlockSearchFilter::Slow.context(Some(4), 10_000),
        BlockSearchFilterContext::Slow(10_000)
    );
    assert_eq!(
        BlockSearchFilter::Unread.context(Some(4), 10_000),
        BlockSearchFilterContext::Unread(Some(4))
    );
}

#[test]
fn navigation_during_matching_updates_refresh_selection_but_not_a_new_query_anchor() {
    for preserving_refresh in [false, true] {
        for navigation in [
            "next",
            "prev",
            "first",
            "last",
            "page_forward",
            "page_backward",
        ] {
            let (mut state, identity, mut build) = pending_match();
            state.hits = (1..=30).map(hit).collect();
            state.selected = 10;
            state.match_anchor = preserving_refresh.then(|| state.selected_anchor().unwrap());
            build.eligible = (1..=30).collect();
            build.result = Some(Ok(block_mode::BlockSearchResults {
                hits: state.hits.clone(),
                capped: false,
            }));
            let eligible = build.eligible.clone();
            match navigation {
                "next" => state.select_next(),
                "prev" => state.select_prev(),
                "first" => state.select_first(),
                "last" => state.select_last(),
                "page_forward" => state.select_page(true),
                "page_backward" => state.select_page(false),
                _ => unreachable!(),
            }
            let expected = if preserving_refresh {
                state.selected
            } else {
                0
            };
            assert!(state.install_match(identity, build, state.zone_version, &eligible));
            assert_eq!(
                state.selected, expected,
                "{navigation}, refresh={preserving_refresh}"
            );
        }
    }
}

#[test]
fn stale_epoch_cannot_mutate_a_reopened_picker_and_stale_sources_force_rebuild() {
    let (mut state, identity, build) = pending_match();
    let eligible = build.eligible.clone();
    state.epoch += 1;
    assert!(!state.install_match(identity, build, state.zone_version, &eligible));
    assert!(
        state.matching,
        "an old completion cannot release a newer worker"
    );
    assert!(state.cache.is_empty());

    let (mut state, identity, build) = pending_match();
    let version = BlockSearchZoneVersion {
        len: 2,
        oldest: Some(1),
        newest: Some(2),
    };
    assert!(!state.install_match(identity, build, version, &eligible));
    assert!(state.rebuild_pending);
    assert_eq!(state.hits, [hit(99)]);
}

#[test]
fn invalid_input_during_matching_keeps_its_diagnostic_and_old_hits_inert() {
    let (mut state, identity, build) = pending_match();
    let eligible = build.eligible.clone();
    assert!(!state.apply_query_input("bad\u{202e}query".into()));
    let diagnostic = state.query_error.clone();
    assert!(!state.install_match(identity, build, state.zone_version, &eligible));
    assert_eq!(state.query_error, diagnostic);
    assert_eq!(state.query, "needle");
    assert!(!state.accepts_hit(&hit(99), identity.session_id, state.zone_version));
    assert!(!state.match_pending);
}

#[test]
fn index_refresh_cannot_acknowledge_a_rejected_input_or_reactivate_old_hits() {
    let mut state = BlockSearchState {
        loading: true,
        match_pending: true,
        query: "needle".into(),
        hits: vec![hit(99)],
        ..Default::default()
    };
    assert!(!state.apply_query_input("bad\u{202e}query".into()));
    let diagnostic = state.query_error.clone();
    // Another completed command can force a replacement index generation
    // while the error is visible; neither boundary acknowledges that input.
    state.release_index_for_rebuild();
    assert_eq!(state.query_error, diagnostic);
    let (_, _, build) = pending_match();
    assert!(!state.install_cache(block_mode::BlockSearchCacheBuild {
        zones: build.cache,
        older_not_indexed: false,
        partial_outputs: 0,
        resident_bytes: 0,
    }));
    assert_eq!(state.query_error, diagnostic);
    assert_eq!(state.cache.len(), 1);
    assert_eq!(state.hits, [hit(99)]);
    assert!(!state.busy());
    assert!(!state.accepts_hit(&hit(99), state.session_id, state.zone_version));
}

#[test]
fn background_job_slot_stays_owned_until_the_exact_worker_returns() {
    let identity = BlockSearchBuildIdentity {
        session_id: 7,
        epoch: 12,
    };
    let cancellation = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut slot = Some(BlockSearchJob {
        identity,
        matching: true,
        cancelled: Arc::clone(&cancellation),
    });
    slot.as_ref().unwrap().cancel();
    assert!(cancellation.load(std::sync::atomic::Ordering::Relaxed));
    assert!(
        slot.is_some(),
        "close/reopen cannot free a worker that is still running"
    );
    assert!(!finish_block_search_job(&mut slot, identity, false));
    assert!(!finish_block_search_job(
        &mut slot,
        BlockSearchBuildIdentity {
            epoch: 11,
            ..identity
        },
        true
    ));
    assert!(!finish_block_search_job(
        &mut slot,
        BlockSearchBuildIdentity {
            session_id: 8,
            ..identity
        },
        true
    ));
    assert!(finish_block_search_job(&mut slot, identity, true));
    assert!(slot.is_none());
    assert!(!finish_block_search_job(&mut slot, identity, true));
}

#[test]
fn duplicate_query_messages_are_free_but_can_clear_a_rejected_paste() {
    let mut state = BlockSearchState {
        query: "needle".into(),
        ..Default::default()
    };
    assert!(!state.apply_query_input("needle".into()));
    state.query_error = Some("rejected input".into());
    assert!(state.apply_query_input("needle".into()));
    assert!(state.apply_query_input("needles".into()));
}

#[test]
fn filters_count_retained_metadata_and_never_infer_success() {
    let mut terminal = TerminalState::new(80, 24);
    terminal.process_input(
        b"\x1b]133;A\x07$ \x1b]133;B\x07command\r\n\x1b]133;C\x07output\r\n\x1b]133;D;0\x07",
    );
    let original = terminal.command_zones.front().unwrap().clone();
    let zones: Vec<_> = [
        (1, Some("success"), Some(0), Some(0)),
        (2, Some("failed"), Some(2), Some(10_000)),
        (3, Some("unknown"), None, Some(10_001)),
        (4, None, Some(2), None),
    ]
    .into_iter()
    .map(|(id, command, exit_code, duration_ms)| {
        let mut zone = original.clone();
        zone.id = id;
        zone.command = command.map(str::to_string);
        zone.exit_code = exit_code;
        zone.duration_ms = duration_ms;
        zone
    })
    .collect();
    for filter in [
        BlockSearchFilter::All,
        BlockSearchFilter::Bookmarked,
        BlockSearchFilter::Slow,
        BlockSearchFilter::Unread,
    ] {
        assert!(filter.matches(&zones[1], true, None, 10_000, || {
            panic!("a metadata-only filter must not inspect command text")
        }));
    }
    let mut bookmarks = block_mode::BlockBookmarks::default();
    for id in [2, 4, 99] {
        bookmarks.toggle(id);
    }
    let counts = BlockSearchFilter::counts(&zones, &bookmarks, Some(2), 10_000);
    assert_eq!(
        BlockSearchFilter::ORDER.map(|f| counts[f as usize]),
        [4, 1, 1, 2, 2, 2, 1]
    );
    let unread = |seen| {
        BlockSearchFilter::counts(&zones, &bookmarks, seen, 10_000)
            [BlockSearchFilter::Unread as usize]
    };
    assert_eq!(unread(None), 4);
    assert_eq!(unread(Some(4)), 0);
    assert_eq!(BlockSearchFilter::counts([], &bookmarks, None, 0), [0; 7]);
}

#[test]
fn command_and_age_use_complete_zone_metadata_before_counting() {
    let mut terminal = TerminalState::new(80, 24);
    for (command, end) in [
        ("cargo test --lib", Some(1001)),
        ("cargo test-next", Some(1001)),
        ("echo cargo test", Some(1001)),
        ("cargo test --old", Some(1000)),
        ("cargo test --unknown", None),
        ("cargo test --future", Some(2001)),
        ("cargo test --cut", Some(1001)),
    ] {
        let encoded = command.replace(' ', "%20");
        terminal.process_input(
            format!(
                "\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n\
             \x1b]133;C;cmdline_url={encoded}\x07panic\r\n\
             \x1b]133;D;exit_code=101\x07"
            )
            .as_bytes(),
        );
        terminal.command_zones.back_mut().unwrap().finished_at_ms = end;
    }
    terminal.command_zones.back_mut().unwrap().command_truncated = true;
    let opened = Some(2000);
    let query = parsed_block_query("@命令：“cargo test” @距今：<1秒 @exit:>0 panic").unwrap();
    assert_eq!(query.text, "panic");
    let counts = BlockSearchFilter::counts(
        query.zones(&terminal, opened),
        &block_mode::BlockBookmarks::default(),
        None,
        1000,
    );
    assert_eq!(counts[BlockSearchFilter::All as usize], 1);
    assert_eq!(counts[BlockSearchFilter::Failed as usize], 1);
    assert_eq!(query.zones(&terminal, opened).next().unwrap().id, 0);
    assert_eq!(query.zones(&terminal, None).count(), 0);
    let missing = parsed_block_query("@cmd:cargo @age:unknown").unwrap();
    assert_eq!(
        missing
            .zones(&terminal, opened)
            .map(|z| z.id)
            .collect::<Vec<_>>(),
        [4, 5]
    );
    let age_only = parsed_block_query("@age:<1s").unwrap();
    assert_eq!(age_only.zones(&terminal, opened).count(), 4);
    // A fragment reads the complete command only, never the displayed output
    // or a clipped prefix. Exclusions do not reject unknown commands.
    let ids = |raw| {
        parsed_block_query(raw)
            .unwrap()
            .zones(&terminal, opened)
            .map(|zone| zone.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids("@cmd:cargo @包含：est @age:<1s -@contains:--lib panic"),
        [1]
    );
    assert!(ids("@contains:panic").is_empty());
    assert!(ids("@contains:--cut").is_empty());
    assert_eq!(ids("-@contains:test panic"), [6]);
}

#[test]
fn excluded_metadata_applies_to_real_zones_before_chip_counts() {
    let mut terminal = TerminalState::new(80, 24);
    for (command, cwd, exit) in [
        ("cargo test", "src", 101),
        ("cargo test", "vendor%2Fpkg", 101),
        ("cargo fmt", "src", 1),
        ("git status", "src", 0),
        ("cargo fmt", "src", 101),
    ] {
        let encoded = command.replace(' ', "%20");
        terminal.process_input(
            format!(
                "\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n\
             \x1b]133;C;cmdline_url={encoded};cwd_url=%2Fwork%2F{cwd}\x07error\r\n\
             \x1b]133;D;exit_code={exit};cwd_url=%2Fwork%2F{cwd}\x07"
            )
            .as_bytes(),
        );
    }
    let last = terminal.command_zones.back_mut().unwrap();
    last.command_truncated = true;
    last.exit_code = None;
    let mut state = BlockSearchState::default();
    assert!(state.apply_query_input(
        "@tree:/work　-@目录树：/work/vendor　-@命令：“cargo fmt” -@exit:0 error".into()
    ));
    let query = parsed_block_query(&state.query).unwrap();
    assert_eq!(query.text, "error");
    assert_eq!(
        query
            .zones(&terminal, None)
            .map(|zone| zone.id)
            .collect::<Vec<_>>(),
        [0, 4]
    );
    let counts = BlockSearchFilter::counts(
        query.zones(&terminal, None),
        &block_mode::BlockBookmarks::default(),
        None,
        1000,
    );
    assert_eq!(counts[BlockSearchFilter::All as usize], 2);
    assert_eq!(counts[BlockSearchFilter::Failed as usize], 1);
    assert!(parsed_block_query("-@exit:unknown")
        .unwrap()
        .zones(&terminal, None)
        .all(|zone| zone.id != 4));
}

#[test]
fn directory_tree_filters_the_same_real_zones_as_history_before_counting() {
    let mut terminal = TerminalState::new(80, 16);
    for (cwd, exit) in [
        ("work", 1),
        ("work%2Fsub", 2),
        ("worker", 2),
        ("work%2Fsub", 0),
    ] {
        terminal.process_input(
            format!(
                "\x1b]133;A\x07$ \x1b]133;B\x07build\r\n\
                 \x1b]133;C;cmdline_url=build;cwd_url=%2F{cwd}\x07done\r\n\
                 \x1b]133;D;exit_code={exit};cwd_url=%2F{cwd}\x07"
            )
            .as_bytes(),
        );
    }
    let mut state = BlockSearchState::default();
    assert!(state.apply_query_input("@目录树：/work @退出码：1..2 build".into()));
    let query = parsed_block_query(&state.query).unwrap();
    let history = block_query::parse_history(&state.query).unwrap();
    assert_eq!(query.text, "build");
    assert_eq!(query.text, history.text);
    assert_eq!(terminal.command_zones.len(), 4);
    for zone in &terminal.command_zones {
        assert_eq!(
            query.includes(zone, None),
            history.matches_history(zone.exit_code.unwrap(), zone.cwd.as_deref(), None),
        );
    }
    assert_eq!(
        query
            .zones(&terminal, None)
            .map(|zone| zone.id)
            .collect::<Vec<_>>(),
        [0, 1]
    );
    let counts = BlockSearchFilter::counts(
        query.zones(&terminal, None),
        &block_mode::BlockBookmarks::default(),
        None,
        1000,
    );
    assert_eq!(counts[BlockSearchFilter::All as usize], 2);
    assert_eq!(counts[BlockSearchFilter::Failed as usize], 2);
    assert_eq!(
        parsed_block_query("@cwd:/work")
            .unwrap()
            .zones(&terminal, None)
            .count(),
        1
    );
}

#[test]
fn real_block_metadata_limits_chips_and_precedes_the_output_regex_hit_cap() {
    use block_mode::{BlockSearchOptions, BlockSearchScope, CachedBlockSearchZone};

    let mut terminal = TerminalState::new(80, 24);
    let noisy = "ERR-99\r\n".repeat(600);
    for (id, exit, ms, cwd, output) in [
        (0, 1, 2000, "work", "quiet\r\nERR-42\r\n"),
        (1, 0, 3200, "work", "ERR-1\r\n"),
        (2, 1, 1999, "work", "ERR-2\r\n"),
        (3, 1, 5500, "work", "quiet\r\n"),
        (4, 1, 3500, "other", noisy.as_str()),
    ] {
        terminal.process_input(
            format!(
                "\x1b]133;A\x07$ \x1b]133;B\x07ERR-{id}\r\n\
             \x1b]133;C;cmdline_url=ERR-{id};cwd_url=%2F{cwd}\x07{output}\
             \x1b]133;D;exit_code={exit};duration_ms={ms};cwd_url=%2F{cwd}\x07"
            )
            .as_bytes(),
        );
    }
    let cache: Vec<_> = terminal
        .command_zones
        .iter()
        .map(|zone| {
            CachedBlockSearchZone::new(
                zone.id,
                zone.command.as_deref(),
                terminal.zone_output_text(zone.id),
            )
        })
        .collect();
    assert_eq!(cache.len(), 5);
    let mut bookmarks = block_mode::BlockBookmarks::default();
    bookmarks.toggle(0);
    bookmarks.toggle(4);
    let query = parsed_block_query("@exit:1 @time:>=2s @cwd:/work ^ERR-[0-9]+$").unwrap();
    let counts = BlockSearchFilter::counts(query.zones(&terminal, None), &bookmarks, Some(2), 5000);
    // #3 matches the metadata even though only its command matches the regex.
    assert_eq!(
        BlockSearchFilter::ORDER.map(|f| counts[f as usize]),
        [2, 2, 0, 1, 1, 1, 0]
    );
    let eligible: std::collections::HashSet<_> =
        query.zones(&terminal, None).map(|z| z.id).collect();
    assert_eq!(eligible, [0, 3].into_iter().collect());

    let search = |filtered: bool| {
        block_mode::browse_or_search_blocks(
            &cache,
            query.text,
            BlockSearchOptions {
                regex: true,
                ..Default::default()
            },
            BlockSearchScope::Output,
            |id| !filtered || eligible.contains(&id),
            || true,
        )
        .unwrap()
        .unwrap()
    };
    let all = search(false);
    assert!(all.capped);
    assert_eq!(all.hits.len(), 500);
    assert!(all.hits.iter().all(|hit| hit.zone_id == 4));

    let filtered = search(true);
    assert!(!filtered.capped);
    assert_eq!(filtered.hits.len(), 1);
    let hit = &filtered.hits[0];
    assert!(hit.is_output_line);
    assert_eq!((hit.zone_id, hit.line_no), (0, 2));
    assert_eq!(hit.line_text, "ERR-42");
    assert_eq!(hit.match_span, Some(0..6));
}

#[test]
fn bulk_fold_and_expand_preserve_live_command_cells_cursor_and_capture() {
    let mut terminal = TerminalState::new(80, 24);
    for command in ["one", "two"] {
        terminal.process_input(format!("\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n\x1b]133;C\x07first line\r\nsecond line\r\n\x1b]133;D;0\x07").as_bytes());
    }
    terminal
        .process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07running\r\n\x1b]133;C\x07live progress\r\n");
    assert!(terminal.is_command_running());
    let ids: Vec<_> = terminal.command_zones.iter().map(|zone| zone.id).collect();
    assert_eq!(ids.len(), 2);
    let capture: Vec<_> = ids
        .iter()
        .map(|id| terminal.zone_output_text(*id))
        .collect();
    let cells = terminal.get_projected_viewport(false).cells().to_vec();
    let cursor = terminal.get_cursor_pos();
    let mut policy = ProjectionPolicy::new();
    assert_eq!(
        set_completed_output_collapsed(&terminal, &mut policy, true),
        2
    );
    assert_eq!(
        set_completed_output_collapsed(&terminal, &mut policy, true),
        0
    );
    assert_eq!(policy.collapsed_zone_ids().collect::<Vec<_>>().len(), 2);
    assert!(ids.iter().all(|id| policy.is_collapsed(*id)));
    assert_eq!(
        set_completed_output_collapsed(&terminal, &mut policy, false),
        2
    );
    assert_eq!(terminal.get_projected_viewport(false).cells(), &cells);
    assert_eq!(terminal.get_cursor_pos(), cursor);
    assert_eq!(
        ids.iter()
            .map(|id| terminal.zone_output_text(*id))
            .collect::<Vec<_>>(),
        capture
    );
    assert!(terminal.is_command_running());
    terminal.process_input(b"\x1b[?1049h");
    assert_eq!(
        set_completed_output_collapsed(&terminal, &mut policy, true),
        0
    );
}
