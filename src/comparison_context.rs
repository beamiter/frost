//! Navigation and optional compact view of the bounded diff emitted by jterm_core.
//! Only the diff is passed here. Command text and directories are never parsed.

use jterm_core::output_compare::{MAX_INPUT_LINES, MAX_RENDER_BYTES};
use std::ops::Range;

const CONTEXT: usize = 3;
const HEADINGS: &str = "--- Earlier retained output\n+++ Later retained output\n";
const WARNINGS: [&str; 3] = [
    "[Earlier output is partial: capture or comparison input limit reached.]\n",
    "[Later output is partial: capture or comparison input limit reached.]\n",
    "[Coarse comparison: alignment budget reached; changed-region counts are not a minimal edit distance.]\n",
];
const NO_NEWLINE: &str = "\\ No newline at end of compared text\n";
const CLIPPED: &str =
    "\n[Comparison display clipped; counts describe the bounded input, not only the lines shown.]\n";

/// Byte ranges include edit prefixes and any associated end-of-line notices.
/// A side with no edits has an empty range and a one-based insertion point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Change {
    pub removed: Range<usize>,
    pub added: Range<usize>,
    pub before: usize,
    pub after: usize,
    pub deletions: usize,
    pub additions: usize,
}

#[derive(Debug)]
pub(crate) struct Layout {
    pub full: Vec<Change>,
    pub compact: Option<(String, Vec<Change>)>,
}

fn line_count(range: &str) -> Option<usize> {
    let (start, count) = range.split_once(',')?;
    if !count.bytes().all(|b| b.is_ascii_digit()) || (count.len() > 1 && count.starts_with('0')) {
        return None;
    }
    let count = count.parse::<usize>().ok()?;
    (count <= MAX_INPUT_LINES && start == if count == 0 { "0" } else { "1" }).then_some(count)
}

/// Parse each source row once, recording its edit group or the current run of
/// unchanged line starts. Unknown formats fall back to the original report.
pub(crate) fn analyze(diff: &str) -> Option<Layout> {
    if diff.len() > MAX_RENDER_BYTES {
        return None;
    }
    let mut body = diff.strip_prefix(HEADINGS)?;
    for warning in WARNINGS {
        body = body.strip_prefix(warning).unwrap_or(body);
    }
    let (hunk, body) = body.split_once('\n')?;
    let (before, after) = hunk
        .strip_prefix("@@ -")?
        .strip_suffix(" @@")?
        .split_once(" +")?;
    let (before_total, after_total) = (line_count(before)?, line_count(after)?);
    let (mut before, mut after) = (0, 0);

    let mut offset = diff.len() - body.len();
    let clipped = body.ends_with(CLIPPED);
    let mut rows = body
        .strip_suffix(CLIPPED)
        .unwrap_or(body)
        .split_inclusive('\n')
        .peekable();
    let mut full: Vec<Change> = Vec::new();
    let mut plan = FoldPlan::default();
    let mut trailing_context = usize::from(clipped);
    while let Some(row) = rows.next() {
        let start = offset;
        offset += row.len();
        if !clipped && !row.ends_with('\n') {
            return None;
        }
        // A clipped report may end partway through a row or its note.
        let note = rows.next_if(|next| next.starts_with('\\'));
        if let Some(note) = note {
            if note != NO_NEWLINE
                && !(clipped && NO_NEWLINE.starts_with(note) && rows.peek().is_none())
            {
                return None;
            }
            offset += note.len();
        }
        let kind = row.as_bytes()[0];
        match kind {
            b' ' => {
                plan.unchanged.push(start);
                if note.is_some() {
                    // Keep the last context window around a terminal note.
                    trailing_context = CONTEXT;
                }
            }
            b'-' | b'+' => {
                if full.is_empty() || !plan.unchanged.is_empty() {
                    plan.fold(start, if full.is_empty() { 0 } else { CONTEXT }, CONTEXT);
                    full.push(Change {
                        removed: start..start,
                        added: start..start,
                        before: before + 1,
                        after: after + 1,
                        deletions: 0,
                        additions: 0,
                    });
                }
                let change = full.last_mut()?;
                if kind == b'-' {
                    if change.additions != 0 {
                        return None;
                    }
                    change.deletions += 1;
                    change.removed.end = offset;
                    change.added = offset..offset;
                } else {
                    change.additions += 1;
                    change.added.end = offset;
                }
            }
            _ => return None,
        }
        if kind != b'+' {
            before += 1;
            if before > before_total || (note.is_some() && before != before_total) {
                return None;
            }
        }
        if kind != b'-' {
            after += 1;
            if after > after_total || (note.is_some() && after != after_total) {
                return None;
            }
        }
    }
    if full.is_empty() || (!clipped && (before != before_total || after != after_total)) {
        return None;
    }
    plan.fold(offset, CONTEXT, trailing_context);
    let compact = plan.render(diff, &full);
    Some(Layout { full, compact })
}

#[derive(Default)]
struct FoldPlan {
    unchanged: Vec<usize>,
    folds: Vec<(Range<usize>, String)>,
}

impl FoldPlan {
    fn fold(&mut self, end: usize, left: usize, right: usize) {
        let len = self.unchanged.len();
        let skip = len.saturating_sub(left + right);
        if skip >= 2 {
            let from = self.unchanged[left];
            let to = self.unchanged.get(len - right).copied().unwrap_or(end);
            self.folds
                .push((from..to, format!("[{skip} unchanged lines omitted]\n")));
        }
        self.unchanged.clear();
    }

    fn render(self, diff: &str, full: &[Change]) -> Option<(String, Vec<Change>)> {
        // Folding short blank lines can increase the size. Check the exact
        // budget before allocating, retaining the full index on overflow.
        let size = self.folds.iter().fold(diff.len(), |size, (range, marker)| {
            size - range.len() + marker.len()
        });
        if self.folds.is_empty() || size > MAX_RENDER_BYTES {
            return None;
        }
        let mut compact = String::with_capacity(size);
        let mut cursor = 0;
        let mut folds = self.folds.into_iter().peekable();
        let mut copy_to = |end| {
            while let Some((range, marker)) = folds.next_if(|(range, _)| range.end <= end) {
                compact.push_str(&diff[cursor..range.start]);
                compact.push_str(&marker);
                cursor = range.end;
            }
            compact.push_str(&diff[cursor..end]);
            cursor = end;
            compact.len()
        };
        let mut changes = full.to_vec();
        for change in &mut changes {
            let start = copy_to(change.removed.start);
            change.removed = start..start + change.removed.len();
            change.added = change.removed.end..change.removed.end + change.added.len();
        }
        copy_to(diff.len());
        Some((compact, changes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jterm_core::output_compare::{compare, OutputSnapshot};

    fn compact_diff(diff: &str) -> Option<String> {
        analyze(diff)?.compact.map(|(text, _)| text)
    }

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
    fn compact_and_full_indexes_name_the_same_groups_and_original_lines() {
        let lead = numbered(1, 11);
        let middle = numbered(11, 21);
        let tail = numbered(21, 31);
        let before = format!("{lead}-- Earlier retained output\n🍏\n{middle}{tail}末尾");
        let after = format!("{lead}{middle}++ Later retained output\n\nλ\n{tail}新");
        let diff = report(&before, &after, true);
        let layout = analyze(&diff).unwrap();
        let (compact, index) = layout.compact.unwrap();
        assert_eq!(layout.full.len(), 3);
        assert_eq!(index.len(), 3);
        assert_ne!(layout.full[0].removed.start, index[0].removed.start);
        for (text, changes) in [(&diff, &layout.full), (&compact, &index)] {
            let [removal, insertion, replacement] = changes.as_slice() else {
                unreachable!()
            };
            for change in changes {
                assert_eq!(change.removed.end, change.added.start);
            }
            assert_eq!((removal.before, removal.after), (11, 11));
            assert_eq!((removal.deletions, removal.additions), (2, 0));
            assert_eq!(
                &text[removal.removed.clone()],
                "--- Earlier retained output\n-🍏\n"
            );
            assert!(removal.added.is_empty());
            assert_eq!((insertion.before, insertion.after), (23, 21));
            assert_eq!((insertion.deletions, insertion.additions), (0, 3));
            assert!(insertion.removed.is_empty());
            assert_eq!(
                &text[insertion.added.clone()],
                "+++ Later retained output\n+\n+λ\n"
            );
            assert_eq!((replacement.before, replacement.after), (33, 34));
            assert_eq!((replacement.deletions, replacement.additions), (1, 1));
            assert_eq!(
                &text[replacement.removed.clone()],
                format!("-末尾\n{NO_NEWLINE}")
            );
            assert_eq!(
                &text[replacement.added.clone()],
                format!("+新\n{NO_NEWLINE}")
            );
        }
    }

    #[test]
    fn one_sided_changes_use_one_based_insertion_points_even_at_eof() {
        for (before, after, line, removed, added) in [
            ("", "雪\n", 1, "", "+雪\n"),
            ("雪\n", "", 1, "-雪\n", ""),
            ("雪\n", "雪\n\n", 2, "", "+\n"),
            ("雪\n\n", "雪\n", 2, "-\n", ""),
        ] {
            let diff = report(before, after, false);
            let layout = analyze(&diff).unwrap();
            assert!(layout.compact.is_none());
            let start = diff.len() - removed.len() - added.len();
            assert_eq!(
                layout.full,
                [Change {
                    removed: start..start + removed.len(),
                    added: start + removed.len()..diff.len(),
                    before: line,
                    after: line,
                    deletions: usize::from(!removed.is_empty()),
                    additions: usize::from(!added.is_empty()),
                }]
            );
        }
    }

    #[test]
    fn clipped_final_note_belongs_to_the_edit_but_the_footer_does_not() {
        let prefix = numbered(1, 12);
        let mut before = format!("{prefix}{}", "\0".repeat(100_000));
        // Space for the clipping notice is only reserved after overflow.
        // Leave an addition beyond the note so the report really overflows.
        let after = format!("{prefix}{}\n", "z".repeat(CLIPPED.len()));
        let original = report(&before, &after, false);
        let room = MAX_RENDER_BYTES - CLIPPED.len() - original.find(NO_NEWLINE).unwrap();
        before.push_str(&"a".repeat(room - 4));
        let diff = report(&before, &after, false);
        assert!(diff.ends_with(CLIPPED));
        let layout = analyze(&diff).unwrap();
        let (compact, index) = layout.compact.unwrap();
        for (text, changes) in [(&diff, &layout.full), (&compact, &index)] {
            assert_eq!(changes.len(), 1);
            let change = &changes[0];
            assert_eq!((change.deletions, change.additions), (1, 0));
            assert!(text[change.removed.clone()].ends_with(&NO_NEWLINE[..4]));
            assert_eq!(&text[change.removed.end..], CLIPPED);
            assert_eq!(change.added, change.removed.end..change.removed.end);
        }
    }

    #[test]
    fn exact_and_coarse_replacements_remain_a_single_group() {
        let prefix = numbered(1, 20);
        let before = format!("{prefix}{}", "old\n".repeat(1500));
        let after = format!("{prefix}{}", "new\n".repeat(1500));
        let diff = report(&before, &after, true);
        // Current repeated-line alignment is exact. Keep the parser
        // compatible with a report that carries the optional coarse notice.
        assert!(!diff.contains(WARNINGS[2]));
        let coarse = diff.replacen("@@ -", &format!("{}@@ -", WARNINGS[2]), 1);
        for diff in [&diff, &coarse] {
            let layout = analyze(&diff).unwrap();
            assert_eq!(layout.full.len(), 1);
            let change = &layout.full[0];
            assert_eq!((change.deletions, change.additions), (1500, 1500));
            assert_eq!(&diff[change.removed.clone()], "-old\n".repeat(1500));
            assert_eq!(&diff[change.added.clone()], "+new\n".repeat(1500));
        }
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
        let layout = analyze(&full).unwrap();
        assert_eq!(layout.full[0].removed.end, full.len() - CLIPPED.len());
        assert_eq!(layout.full[0].deletions, 1);
    }

    #[test]
    fn no_alternative_when_identical_short_or_not_a_core_diff() {
        let text = numbered(1, 48);
        assert_eq!(compact_diff(&report(&text, &text, true)), None);
        assert!(analyze(&report(&text, &text, false)).is_none());
        assert_eq!(compact_diff(&report("one\na\n", "one\nb\n", false)), None);
        let full = report(&text, &format!("{text}new\n"), false);
        assert!(compact_diff(&full).unwrap().ends_with(" 行47\n+new\n"));
        for invalid in [
            full.replace("@@ -", "@@ ?"),
            full.replace("+new", "!new"),
            full.replace(" 行1\n", ""),
            full.replace("@@ -", "[unknown warning]\n@@ -"),
            full.replace(" 行1\n", &format!(" 行1\n{NO_NEWLINE}")),
            report("a\n", "b\n", false).replace("-a\n+b\n", "+b\n-a\n"),
            "x".repeat(MAX_RENDER_BYTES + 1),
        ] {
            assert_eq!(compact_diff(&invalid), None);
            assert!(analyze(&invalid).is_none());
        }
    }
}
