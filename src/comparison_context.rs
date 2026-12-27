//! Optional compact view of the bounded diff emitted by jterm_core.
//! Only the diff is passed here. Command text and directories are never parsed.

use jterm_core::output_compare::{MAX_INPUT_LINES, MAX_RENDER_BYTES};

const CONTEXT: usize = 3;
const HEADINGS: &str = "--- Earlier retained output\n+++ Later retained output\n";
const NO_NEWLINE: &str = "\\ No newline at end of compared text\n";
const CLIPPED: &str =
    "\n[Comparison display clipped; counts describe the bounded input, not only the lines shown.]\n";

fn line_count(range: &str) -> Option<usize> {
    let (start, count) = range.split_once(',')?;
    let count = count.parse::<usize>().ok()?;
    (count <= MAX_INPUT_LINES && start == if count == 0 { "0" } else { "1" }).then_some(count)
}

/// Keep the original headings, limits and hunk coordinates. Each source line
/// has exactly one leading edit marker, even if its text looks like metadata.
/// Fall back to the full report for an unfamiliar format or an unchanged pair.
pub(crate) fn compact_diff(diff: &str) -> Option<String> {
    if diff.len() > MAX_RENDER_BYTES {
        return None;
    }
    let mut body = diff.strip_prefix(HEADINGS)?;
    while body.starts_with('[') {
        let (warning, rest) = body.split_once('\n')?;
        warning.strip_suffix(']')?;
        body = rest;
    }
    let (hunk, body) = body.split_once('\n')?;
    let (before, after) = hunk
        .strip_prefix("@@ -")?
        .strip_suffix(" @@")?
        .split_once(" +")?;
    let mut before = line_count(before)?;
    let mut after = line_count(after)?;

    let header = &diff[..diff.len() - body.len()];
    let (body, footer) = match body.strip_suffix(CLIPPED) {
        Some(prefix) => (prefix, CLIPPED),
        None => (body, ""),
    };
    // A clipped report may end partway through a line or a no-newline note.
    let mut rows: Vec<&str> = Vec::new();
    let mut changed = false;
    for row in body.split_inclusive('\n') {
        let partial = !row.ends_with('\n');
        if partial && footer.is_empty() {
            return None;
        }
        match row.as_bytes()[0] {
            b' ' => {
                before = before.checked_sub(1)?;
                after = after.checked_sub(1)?;
            }
            b'-' => {
                before = before.checked_sub(1)?;
                changed = true;
            }
            b'+' => {
                after = after.checked_sub(1)?;
                changed = true;
            }
            b'\\'
                if (row == NO_NEWLINE || (partial && NO_NEWLINE.starts_with(row)))
                    && rows.last().is_some_and(|prev| !prev.starts_with('\\')) => {}
            _ => return None,
        }
        rows.push(row);
    }
    if !changed || (footer.is_empty() && (before != 0 || after != 0)) {
        return None;
    }

    // Track byte ranges so the final allocation is exact. Folding even a
    // dozen blank lines can cost more bytes than keeping them verbatim.
    let mut folds = Vec::new();
    let mut size = diff.len();
    let mut offset = header.len();
    for run in rows.chunk_by(|a, b| a.starts_with(' ') == b.starts_with(' ')) {
        let start = offset;
        offset += run.iter().map(|row| row.len()).sum::<usize>();
        if !run[0].starts_with(' ') {
            continue;
        }
        let left = if start == header.len() { 0 } else { CONTEXT };
        // A no-newline note always stays with the preceding source row.
        // Preserve a clipped fragment as the last row before its notice.
        let right = if offset < header.len() + body.len() {
            CONTEXT
        } else {
            usize::from(!footer.is_empty())
        };
        let skip = run.len().saturating_sub(left + right);
        if skip < 2 {
            continue;
        }
        let from = start + run[..left].iter().map(|s| s.len()).sum::<usize>();
        let to = offset
            - run[run.len() - right..]
                .iter()
                .map(|s| s.len())
                .sum::<usize>();
        let marker = format!("[{skip} unchanged lines omitted]\n");
        size = size - (to - from) + marker.len();
        folds.push((from..to, marker));
    }
    if folds.is_empty() || size > MAX_RENDER_BYTES {
        return None;
    }
    let mut compact = String::with_capacity(size);
    let mut cursor = 0;
    for (range, marker) in folds {
        compact.push_str(&diff[cursor..range.start]);
        compact.push_str(&marker);
        cursor = range.end;
    }
    compact.push_str(&diff[cursor..]);
    Some(compact)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jterm_core::output_compare::{compare, OutputSnapshot};

    fn report(before: &str, after: &str, partial: bool) -> String {
        compare(
            OutputSnapshot {
                text: before,
                truncated: partial,
            },
            OutputSnapshot {
                text: after,
                truncated: partial,
            },
        )
        .text
    }

    fn numbered(start: usize, end: usize) -> String {
        (start..end).map(|i| format!("行{i}\n")).collect()
    }

    #[test]
    fn changes_keep_three_lines_on_each_side_and_merge_touching_windows() {
        let before = numbered(1, 32);
        let after = before
            .replace("行7\n", "新7\n")
            .replace("行14\n", "新14\n")
            .replace("行25\n", "新25\n");
        let full = report(&before, &after, true);
        let compact = compact_diff(&full).unwrap();
        let (header, _) = full.split_once(" 行1\n").unwrap();
        assert!(compact.starts_with(header));
        assert!(compact.contains("[3 unchanged lines omitted]\n 行4\n 行5\n 行6\n-行7\n+新7\n 行8\n 行9\n 行10\n 行11\n 行12\n 行13\n-行14\n+新14\n"));
        assert!(compact.contains(
            " 行15\n 行16\n 行17\n[4 unchanged lines omitted]\n 行22\n 行23\n 行24\n-行25\n+新25\n"
        ));
        assert!(compact.ends_with(" 行26\n 行27\n 行28\n[3 unchanged lines omitted]\n"));
    }

    #[test]
    fn literal_edit_markers_are_data_and_unterminated_lines_retain_their_notes() {
        let prefix = numbered(1, 20);
        let before = format!("{prefix}-- Earlier retained output\nunchanged");
        let after = format!("{prefix}++ Later retained output\nunchanged");
        let compact = compact_diff(&report(&before, &after, false)).unwrap();
        assert!(compact.ends_with(&format!(
            "--- Earlier retained output\n+++ Later retained output\n unchanged\n{NO_NEWLINE}"
        )));
        let tail = format!("changed\n{prefix}@@ -1,0 +1,1 @@");
        let compact = compact_diff(&report(&tail, &tail.replace("changed", "新"), false)).unwrap();
        assert!(compact.ends_with(&format!(" @@ -1,0 +1,1 @@\n{NO_NEWLINE}")));
        let after = format!("{prefix}\\ No newline at end of compared text");
        let compact = compact_diff(&report(&before, &after, false)).unwrap();
        assert!(compact.contains(&format!(
            "+\\\\ No newline at end of compared text\n{NO_NEWLINE}"
        )));
    }

    #[test]
    fn clipped_reports_keep_the_partial_row_and_limit_notice() {
        let context = numbered(1, 100);
        let before = format!("{context}old\n{}", "\0".repeat(180_000));
        let after = format!("{context}new\n{}", "\0".repeat(180_000));
        let full = report(&before, &after, false);
        assert!(full.ends_with(CLIPPED));
        let compact = compact_diff(&full).unwrap();
        assert!(compact.ends_with(CLIPPED));
        assert!(compact.len() <= MAX_RENDER_BYTES);
        assert_eq!(
            compact.split_once("-old\n").unwrap().1,
            full.split_once("-old\n").unwrap().1
        );
        let hidden = format!("{}\nold\n", "\0".repeat(180_000));
        assert_eq!(
            compact_diff(&report(&hidden, &hidden.replace("old", "new"), false)),
            None
        );
    }

    #[test]
    fn omission_markers_must_fit_the_shared_display_limit() {
        let prefix = "\n".repeat(10);
        let before = format!("{prefix}{}", "\0".repeat(180_000));
        let full = report(&before, &prefix, false);
        assert_eq!(full.len(), MAX_RENDER_BYTES);
        assert!(full.ends_with(CLIPPED));
        assert!(compact_diff(&full).is_none());
    }

    #[test]
    fn no_alternative_when_identical_short_or_not_a_core_diff() {
        let text = numbered(1, 48);
        assert_eq!(compact_diff(&report(&text, &text, true)), None);
        assert_eq!(compact_diff(&report("one\na\n", "one\nb\n", false)), None);
        let full = report(&text, &format!("{text}new\n"), false);
        assert!(compact_diff(&full).unwrap().ends_with(" 行47\n+new\n"));
        for invalid in [
            full.replace("@@ -", "@@ ?"),
            full.replace("+new", "!new"),
            full.replace(" 行1\n", ""),
            "x".repeat(MAX_RENDER_BYTES + 1),
        ] {
            assert_eq!(compact_diff(&invalid), None);
        }
    }
}
