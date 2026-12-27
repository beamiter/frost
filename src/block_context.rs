//! Context belongs to a single indexed command block. Both display and copy
//! use the same logical rows, including blank ones and unterminated final rows.

use crate::block_hit_copy::{self, CopyError, MAX_COPY_BYTES};
use crate::block_mode::{BlockSearchHit, CachedBlockSearchZone, BLOCK_SEARCH_LINE_CHARS};
use crate::review_text;

const RADIUS: usize = 2;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Context {
    pub before: Vec<Neighbor>,
    pub after: Vec<Neighbor>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Neighbor {
    pub line_no: usize,
    pub text: String,
}

struct Window<'a> {
    before: Vec<&'a str>,
    entry: &'a str,
    after: Vec<&'a str>,
}

fn window<'a>(
    cache: &'a [CachedBlockSearchZone],
    hit: &BlockSearchHit,
) -> Result<Window<'a>, CopyError> {
    let (zone, entry) = block_hit_copy::source(cache, hit)?;
    let output = zone.output.as_deref().unwrap_or_default();
    let (left, right) = if hit.is_output_line {
        // The validated range excludes the current row's LF or CRLF.
        // Read backwards from it to avoid scanning every preceding row.
        let left = &output[..hit.source_bytes.start];
        let tail = &output[hit.source_bytes.end..];
        let right = tail.split_once('\n').map_or("", |(_, rest)| rest);
        (left, right)
    } else {
        ("", output)
    };
    let mut before: Vec<_> = left.lines().rev().take(RADIUS).collect();
    before.reverse();
    let after: Vec<_> = right.lines().take(RADIUS).collect();
    if before.len() != hit.line_no.saturating_sub(1).min(RADIUS)
        || hit.line_no.checked_add(after.len()).is_none()
    {
        return Err(CopyError::Stale);
    }
    Ok(Window {
        before,
        entry,
        after,
    })
}

fn neighbors(lines: Vec<&str>, start: usize) -> Vec<Neighbor> {
    lines
        .into_iter()
        .enumerate()
        .map(|(offset, line)| Neighbor {
            line_no: start + offset,
            text: review_text::visible_bounded_chars(line, 8 * 1024, BLOCK_SEARCH_LINE_CHARS),
        })
        .collect()
}

pub(crate) fn preview(cache: &[CachedBlockSearchZone], hit: &BlockSearchHit) -> Option<Context> {
    let rows = window(cache, hit).ok()?;
    let first = hit.line_no - rows.before.len();
    Some(Context {
        before: neighbors(rows.before, first),
        after: neighbors(rows.after, hit.line_no.saturating_add(1)),
    })
}

pub(crate) fn copy(
    cache: &[CachedBlockSearchZone],
    hit: &BlockSearchHit,
) -> Result<String, CopyError> {
    let rows = window(cache, hit)?;
    // lines() normalizes CRLF inside multiline commands. Preserve a blank hit
    // and any final command newline when no output follows it.
    let trailing = rows.entry.is_empty() || (rows.after.is_empty() && rows.entry.ends_with('\n'));
    let lines = rows
        .before
        .into_iter()
        .chain(rows.entry.lines())
        .chain(trailing.then_some(""))
        .chain(rows.after);
    let mut text = String::new();
    for (index, line) in lines.enumerate() {
        if text.len() + usize::from(index != 0) + line.len() > MAX_COPY_BYTES {
            return Err(CopyError::TooLarge);
        }
        if index != 0 {
            text.push('\n');
        }
        text.push_str(line);
    }
    if text.is_empty() {
        Err(CopyError::Empty)
    } else if review_text::message_is_unsafe(&text) {
        Err(CopyError::Unsafe)
    } else {
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block_mode::{
        metadata_block_search_hit, search_blocks, search_blocks_with_options, BlockSearchOptions,
        BlockSearchScope,
    };

    fn lines(rows: &[Neighbor]) -> Vec<(usize, &str)> {
        rows.iter()
            .map(|row| (row.line_no, row.text.as_str()))
            .collect()
    }

    #[test]
    fn repeated_hits_use_their_own_neighbors_without_crossing_block_boundaries() {
        let cache = [
            CachedBlockSearchZone::new(0, None, Some("outside".into())),
            CachedBlockSearchZone::new(
                1,
                Some("cmd"),
                Some("hit\r\nβ\r\n\r\nHIT\n\tδ \r\n尾\nhit".into()),
            ),
            CachedBlockSearchZone::new(2, None, Some("outside".into())),
        ];
        let hits = search_blocks(&cache, "hit").hits;
        let group = preview(&cache, &hits[1]).unwrap();
        assert_eq!(lines(&group.before), [(2, "β"), (3, "")]);
        assert_eq!(lines(&group.after), [(5, "\\tδ "), (6, "尾")]);
        assert_eq!(copy(&cache, &hits[1]).unwrap(), "β\n\nHIT\n\tδ \n尾");
        assert_eq!(copy(&cache, &hits[0]).unwrap(), "hit\nβ\n");
        assert_eq!(copy(&cache, &hits[2]).unwrap(), "\tδ \n尾\nhit");
    }

    #[test]
    fn command_browse_keeps_every_command_line_and_only_the_first_two_output_lines() {
        for command in ["\n  first\r\nsecond", "\n  first\r\nsecond\r\n"] {
            let cache = [CachedBlockSearchZone::new(
                4,
                Some(command),
                Some("\r\nresult \nextra\n".into()),
            )];
            let hit = metadata_block_search_hit(&cache[0], BlockSearchScope::All).unwrap();
            let group = preview(&cache, &hit).unwrap();
            assert!(group.before.is_empty());
            assert_eq!(lines(&group.after), [(1, ""), (2, "result ")]);
            assert_eq!(copy(&cache, &hit).unwrap(), "\n  first\nsecond\n\nresult ");
        }
        let cache = [CachedBlockSearchZone::new(5, Some("cmd\r\n"), None)];
        let hit = metadata_block_search_hit(&cache[0], BlockSearchScope::All).unwrap();
        let group = preview(&cache, &hit).unwrap();
        assert!(group.before.is_empty() && group.after.is_empty());
        assert_eq!(copy(&cache, &hit).unwrap(), "cmd\n");
    }

    #[test]
    fn blank_hits_count_as_rows_but_a_single_empty_row_cannot_clear_the_clipboard() {
        for (output, expected) in [
            ("before\n\r\nafter\n", Ok("before\n\nafter".to_string())),
            ("\n", Err(CopyError::Empty)),
        ] {
            let cache = [CachedBlockSearchZone::new(1, None, Some(output.into()))];
            let hits = search_blocks_with_options(
                &cache,
                "^$",
                BlockSearchOptions {
                    regex: true,
                    ..Default::default()
                },
            )
            .unwrap()
            .hits;
            assert_eq!(hits.len(), 1);
            assert_eq!(copy(&cache, &hits[0]), expected);
        }
    }

    #[test]
    fn display_escapes_neighbors_but_copy_checks_the_entire_original_window() {
        for unsafe_text in ["\u{202e}", "\r", "\u{fffd}", "\u{1b}"] {
            let cache = [CachedBlockSearchZone::new(
                1,
                None,
                Some(format!("\tbefore\nhit\n{unsafe_text}end")),
            )];
            let hit = search_blocks(&cache, "hit").hits.remove(0);
            let group = preview(&cache, &hit).unwrap();
            assert_eq!(group.before[0].text, "\\tbefore");
            assert_eq!(copy(&cache, &hit), Err(CopyError::Unsafe));
        }
        let cache = [CachedBlockSearchZone::new(
            1,
            None,
            Some("\u{1b}\na\nb\nhit".into()),
        )];
        let hit = search_blocks(&cache, "hit").hits.remove(0);
        assert_eq!(copy(&cache, &hit).unwrap(), "a\nb\nhit");
    }

    #[test]
    fn copy_limit_includes_separators_and_unclipped_utf8_content() {
        let long = "界".repeat((MAX_COPY_BYTES - 4) / 3);
        let cache = [CachedBlockSearchZone::new(
            1,
            None,
            Some(format!("hit\r\n{long}")),
        )];
        let mut hit = search_blocks(&cache, "hit").hits.remove(0);
        let group = preview(&cache, &hit).unwrap();
        assert!(group.after[0].text.ends_with('…'));
        assert!(group.after[0].text.chars().count() <= BLOCK_SEARCH_LINE_CHARS);
        assert_eq!(copy(&cache, &hit).unwrap().len(), MAX_COPY_BYTES);
        let bigger = [CachedBlockSearchZone::new(
            1,
            None,
            Some(format!("hit\r\n{long}!")),
        )];
        assert_eq!(copy(&bigger, &hit), Err(CopyError::TooLarge));
        assert_eq!(copy(&[], &hit), Err(CopyError::Stale));
        hit.source_bytes.end -= 1;
        assert!(preview(&cache, &hit).is_none());
        assert_eq!(copy(&cache, &hit), Err(CopyError::Stale));
    }
}
