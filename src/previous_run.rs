//! Pair retained command snapshots by exact, pane-local identity for read-only review.

use crate::block_mode::command_text_is_unsafe;
use crate::terminal::TerminalState;
use std::path::Path;

/// Walk backward from the selected block, or the newest completed command.
/// Never infer a directory from the current prompt or resolve a reported path
/// on this machine. Reported metadata is useful for comparison only.
pub(crate) fn previous_pair(
    terminal: &TerminalState,
    selected: &[u64],
) -> Result<[u64; 2], String> {
    let mut older = terminal.command_zones.iter().rev();
    let current = match selected {
        [] => older
            .find(|zone| {
                // A truncated capture can lack text. It still represents a
                // command, and must fail the identity check below.
                zone.command_truncated
                    || zone
                        .command
                        .as_deref()
                        .is_some_and(|text| !text.trim().is_empty())
            })
            .ok_or("No retained command to compare in this pane.")?,
        [id] => older
            .find(|zone| zone.id == *id)
            .ok_or("The selected block is no longer retained. Select a command again.")?,
        _ => return Err("Select one command, or use Compare output with two blocks.".into()),
    };
    let command = current
        .command
        .as_deref()
        .filter(|text| {
            current.command_exact
                && !current.command_truncated
                && !text.trim().is_empty()
                && !command_text_is_unsafe(text)
        })
        .ok_or("Exact command unavailable. Select two command blocks to compare manually.")?;
    let cwd = current
        .cwd
        .as_deref()
        .filter(|path| {
            Path::new(path).is_absolute()
                && !path.contains('\u{fffd}')
                && jterm_core::execution_journal::is_valid_jsh_cwd(path)
        })
        .ok_or("No reliable directory recorded. Select two command blocks to compare manually.")?;

    // Output availability is checked by the comparison worker. A missing
    // capture must never cause us to substitute an older run.
    let previous = older
        .find(|zone| {
            zone.command_exact
                && !zone.command_truncated
                && zone.command.as_deref() == Some(command)
                && zone.cwd.as_deref() == Some(cwd)
        })
        .ok_or(
            "No earlier exact match in this directory. Select two blocks to compare manually.",
        )?;
    Ok([previous.id, current.id])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(terminal: &mut TerminalState, command: &str, cwd: &str) {
        terminal.process_input(
            format!(
                "\x1b]133;A\x07$ \x1b]133;B\x07check\r\n\x1b]133;C;cmdline_url={command};cwd_url={cwd}\x07out\r\n\x1b]133;D;0\x07"
            )
            .as_bytes(),
        );
    }

    #[test]
    fn search_starts_at_selected_command_or_latest_non_background_record() {
        let mut terminal = TerminalState::new(80, 24);
        assert!(previous_pair(&terminal, &[]).is_err());
        for (command, cwd) in [
            ("check", "%2Fwork"),
            ("Check", "%2Fwork"),
            ("check", "%2Fother"),
            ("check%20", "%2Fwork"),
            ("check", "%2Fwork"),
            ("check", "%2Fwork"),
        ] {
            run(&mut terminal, command, cwd);
        }
        terminal
            .process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07notice\x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(terminal.command_zones.len(), 7);
        assert_eq!(previous_pair(&terminal, &[]).unwrap(), [4, 5]);
        assert_eq!(previous_pair(&terminal, &[4]).unwrap(), [0, 4]);
        for selection in [&[0][..], &[2], &[6], &[0, 4], &[999]] {
            assert!(previous_pair(&terminal, selection).is_err());
        }
    }

    #[test]
    fn never_substitute_an_older_pair_for_a_command_without_an_exact_identity() {
        let mut terminal = TerminalState::new(80, 24);
        for _ in 0..3 {
            run(&mut terminal, "check", "%2Fwork");
        }
        terminal.command_zones[2].command_truncated = true;
        terminal.command_zones[2].command = None;
        assert!(previous_pair(&terminal, &[]).is_err());
        terminal.command_zones[2].command = Some("check".into());
        terminal.command_zones[2].command_truncated = false;
        terminal.command_zones[1].command_exact = false;
        assert_eq!(previous_pair(&terminal, &[]).unwrap(), [0, 2]);
        terminal.command_zones[2].command_truncated = true;
        assert!(previous_pair(&terminal, &[]).is_err());
        terminal.command_zones[2].command_truncated = false;
        terminal.command_zones[2].command_exact = false;
        assert!(previous_pair(&terminal, &[]).is_err());
        terminal.command_zones[2].command_exact = true;
        for cwd in [
            None,
            Some("relative"),
            Some("/bad\npath"),
            Some("/bad\u{fffd}"),
        ] {
            for zone in &mut terminal.command_zones {
                zone.cwd = cwd.map(str::to_owned);
            }
            assert!(previous_pair(&terminal, &[]).is_err());
        }
    }

    #[test]
    fn nearest_match_is_preserved_even_when_its_output_is_unavailable() {
        let mut terminal = TerminalState::new(80, 12);
        for _ in 0..3 {
            run(&mut terminal, "check", "%2Fwork");
        }
        terminal.command_zones[1].captured_output = None;
        terminal.command_zones[1].captured_output_evicted = true;
        let pair = previous_pair(&terminal, &[]).unwrap();
        assert_eq!(pair, [1, 2]);
        let snapshot = crate::block_export::snapshot_selected(&terminal, 42, &pair).unwrap();
        assert!(snapshot.blocks[0].output_unavailable);
    }
}
