//! Copy directly from the same original-case cache that supplied a search
//! result. Preview clipping, display escaping and lowercasing are lossy.

use crate::block_mode::{BlockSearchHit, CachedBlockSearchZone};

pub(crate) const MAX_COPY_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopyPart {
    Entry,
    Match,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopyError {
    Stale,
    NoMatch,
    Empty,
    Unsafe,
    TooLarge,
    Incomplete,
}

/// The picker checks session, generation and hit identity before calling.
/// Validate the recorded byte boundaries locally so copying a late line
/// never requires walking all preceding output again.
pub(crate) fn source<'a>(
    cache: &'a [CachedBlockSearchZone],
    hit: &BlockSearchHit,
) -> Result<(&'a CachedBlockSearchZone, &'a str), CopyError> {
    let zone = cache
        .iter()
        .find(|zone| zone.zone_id == hit.zone_id)
        .ok_or(CopyError::Stale)?;
    Ok((zone, entry_text(zone, hit)?))
}

fn entry_text<'a>(
    zone: &'a CachedBlockSearchZone,
    hit: &BlockSearchHit,
) -> Result<&'a str, CopyError> {
    let source = if hit.is_output_line {
        zone.output.as_deref()
    } else {
        zone.command.as_deref()
    }
    .ok_or(CopyError::Stale)?;
    let range = &hit.source_bytes;
    let entry = source.get(range.clone()).ok_or(CopyError::Stale)?;
    if hit.is_output_line {
        // str::lines strips LF or CRLF and omits a final empty row.
        let after = &source[range.end..];
        let ends_line = after.is_empty()
            || after.starts_with("\r\n")
            || (after.starts_with('\n') && !entry.ends_with('\r'));
        if hit.line_no == 0
            || (hit.line_no == 1) != (range.start == 0)
            || range.start == source.len()
            || (range.start > 0 && source.as_bytes()[range.start - 1] != b'\n')
            || !ends_line
            || entry.contains('\n')
        {
            return Err(CopyError::Stale);
        }
    } else if hit.line_no != 0 || entry.len() != source.len() {
        return Err(CopyError::Stale);
    }
    Ok(entry)
}

pub(crate) fn extract<'a>(
    cache: &'a [CachedBlockSearchZone],
    hit: &BlockSearchHit,
    part: CopyPart,
) -> Result<&'a str, CopyError> {
    let (_, entry) = source(cache, hit)?;
    let text = match part {
        CopyPart::Entry => entry,
        CopyPart::Match => {
            let range = &hit.source_bytes;
            let matched = hit.matched_bytes.as_ref().ok_or(CopyError::NoMatch)?;
            if matched.start < range.start || matched.end < matched.start {
                return Err(CopyError::Stale);
            }
            let text = entry
                .get(matched.start - range.start..matched.end - range.start)
                .ok_or(CopyError::Stale)?;
            if text.is_empty() {
                return Err(CopyError::NoMatch);
            }
            text
        }
    };
    // Only the requested bytes reach the clipboard. A short, safe match
    // stays usable even in an oversized line or alongside an escaped control.
    if text.is_empty() {
        Err(CopyError::Empty)
    } else if text.len() > MAX_COPY_BYTES {
        Err(CopyError::TooLarge)
    } else if crate::review_text::message_is_unsafe(text) {
        Err(CopyError::Unsafe)
    } else {
        Ok(text)
    }
}

/// The result list is newest block first, with commands before their
/// matching output lines. Resolve each block at most once, without sorting
/// the hits or consulting clipped previews. Only publish a complete payload.
pub(crate) fn results(
    cache: &[CachedBlockSearchZone],
    hits: &[BlockSearchHit],
) -> Result<String, CopyError> {
    let mut zones = cache.iter().rev();
    let mut entries = Vec::with_capacity(hits.len());
    let mut bytes = 0;
    for block in hits.chunk_by(|a, b| a.zone_id == b.zone_id) {
        let zone = zones
            .find(|z| z.zone_id == block[0].zone_id)
            .ok_or(CopyError::Stale)?;
        for hit in block {
            let entry = entry_text(zone, hit)?;
            bytes += usize::from(!entries.is_empty()) + entry.len();
            if bytes > MAX_COPY_BYTES {
                return Err(CopyError::TooLarge);
            }
            if crate::review_text::message_is_unsafe(entry) {
                return Err(CopyError::Unsafe);
            }
            entries.push(entry);
        }
    }
    if entries.iter().all(|entry| entry.is_empty()) {
        return Err(CopyError::Empty);
    }
    Ok(entries.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block_mode::{
        metadata_block_search_hit, search_blocks, search_blocks_with_options, BlockSearchOptions,
        BlockSearchScope,
    };
    use CopyPart::{Entry, Match};

    #[test]
    fn batch_copies_original_entries_in_picker_order_even_for_identical_rows() {
        let line = format!("\t{}ERROR  ", "界".repeat(400));
        let cache = [
            CachedBlockSearchZone::new(1, Some("older"), Some("first error\r\nnoise".into())),
            CachedBlockSearchZone::new(3, Some("unrelated"), None),
            CachedBlockSearchZone::new(
                4,
                Some("report error\nsecond line"),
                Some(format!("{line}\r\n{line}\n")),
            ),
        ];
        let hits = search_blocks(&cache, "error").hits;
        assert_eq!(hits.len(), 4);
        assert_ne!(hits[1].line_text, line);
        assert_eq!(
            results(&cache, &hits).unwrap(),
            format!("report error\nsecond line\n{line}\n{line}\nfirst error")
        );
        let browse: Vec<_> = cache
            .iter()
            .rev()
            .filter_map(|z| metadata_block_search_hit(z, BlockSearchScope::All))
            .collect();
        assert_eq!(
            results(&cache, &browse).unwrap(),
            "report error\nsecond line\nunrelated\nolder"
        );
    }

    #[test]
    fn batch_rejects_stale_or_unsafe_tail_without_returning_a_prefix() {
        let cache = [
            CachedBlockSearchZone::new(1, None, Some("hit\u{202e}".into())),
            CachedBlockSearchZone::new(2, None, Some("hit".into())),
        ];
        let mut hits = search_blocks(&cache, "hit").hits;
        assert_eq!(results(&cache, &hits), Err(CopyError::Unsafe));
        assert_eq!(results(&cache[1..], &hits), Err(CopyError::Stale));
        assert_eq!(results(&cache, &[]), Err(CopyError::Empty));
        assert_eq!(extract(&cache, &hits[0], Entry), Ok("hit"));
        hits[1].source_bytes.end = usize::MAX;
        assert_eq!(results(&cache, &hits), Err(CopyError::Stale));
    }

    #[test]
    fn batch_accounts_for_each_separator_and_never_copies_only_blank_matches() {
        for extra in [0, 1] {
            let text = format!("{}\n界", "x".repeat(MAX_COPY_BYTES - 4 + extra));
            let cache = [CachedBlockSearchZone::new(0, None, Some(text.clone()))];
            let hits = search_blocks_with_options(
                &cache,
                "^",
                BlockSearchOptions {
                    regex: true,
                    ..Default::default()
                },
            )
            .unwrap()
            .hits;
            assert_eq!(
                results(&cache, &hits),
                if extra == 0 {
                    Ok(text)
                } else {
                    Err(CopyError::TooLarge)
                }
            );
        }
        let cache = [CachedBlockSearchZone::new(
            0,
            None,
            Some("\n\r\ntext\n".into()),
        )];
        let hits = search_blocks_with_options(
            &cache,
            "^",
            BlockSearchOptions {
                regex: true,
                ..Default::default()
            },
        )
        .unwrap()
        .hits;
        assert_eq!(results(&cache, &hits[..2]), Err(CopyError::Empty));
        assert_eq!(results(&cache, &hits).unwrap(), "\n\ntext");
    }

    #[test]
    fn clipped_unicode_hit_uses_the_original_case_and_exact_logical_line() {
        let line = format!("\t{}İSTANBUL  ", "界".repeat(400));
        let cache = [
            CachedBlockSearchZone::new(1, None, Some("distractor".into())),
            CachedBlockSearchZone::new(2, None, Some(format!("前\r\n{line}\r\nafter"))),
        ];
        let hits = search_blocks(&cache, "i\u{307}stanbul").hits;
        let hit = &hits[0];
        assert_eq!(hit.line_no, 2);
        assert_ne!(hit.line_text, line);
        assert_eq!(extract(&cache, hit, Entry), Ok(line.as_str()));
        assert_eq!(extract(&cache, hit, Match), Ok("İSTANBUL"));
    }

    #[test]
    fn browse_copies_the_whole_command_or_first_meaningful_output_line() {
        let command = "\n  echo first\n\techo second  ";
        let cache = [CachedBlockSearchZone::new(
            4,
            Some(command),
            Some("\r\n \n  result\t".into()),
        )];
        let hit = metadata_block_search_hit(&cache[0], BlockSearchScope::All).unwrap();
        assert_eq!(extract(&cache, &hit, Entry), Ok(command));
        assert_eq!(extract(&cache, &hit, Match), Err(CopyError::NoMatch));
        let out = metadata_block_search_hit(&cache[0], BlockSearchScope::Output).unwrap();
        assert_eq!(extract(&cache, &out, Entry), Ok("  result\t"));
        let mut hit = search_blocks(&cache, "second").hits.remove(0);
        assert_eq!(extract(&cache, &hit, Match), Ok("second"));
        hit.source_bytes.start = 1;
        assert_eq!(extract(&cache, &hit, Entry), Err(CopyError::Stale));
    }

    #[test]
    fn zero_width_regex_and_blank_output_never_clear_the_clipboard() {
        let cache = [CachedBlockSearchZone::new(
            3,
            None,
            Some("\r\nlast\n".into()),
        )];
        let hits = search_blocks_with_options(
            &cache,
            "^",
            BlockSearchOptions {
                regex: true,
                ..Default::default()
            },
        )
        .unwrap()
        .hits;
        assert_eq!(extract(&cache, &hits[0], Entry), Err(CopyError::Empty));
        assert_eq!(extract(&cache, &hits[1], Entry), Ok("last"));
        for hit in &hits {
            assert_eq!(extract(&cache, hit, Match), Err(CopyError::NoMatch));
        }
    }

    #[test]
    fn rejects_missing_zones_partial_lines_cross_line_and_invalid_utf8_ranges() {
        let cache = [CachedBlockSearchZone::new(
            8,
            None,
            Some("a\n界b\r\nx\n".into()),
        )];
        let hit = search_blocks(&cache, "界").hits.remove(0);
        assert_eq!(extract(&[], &hit, Entry), Err(CopyError::Stale));
        for range in [0..6, 3..6, 5..6, 2..5, 2..7, 2..9, 10..10, 2..usize::MAX] {
            let mut invalid = hit.clone();
            invalid.source_bytes = range;
            assert_eq!(extract(&cache, &invalid, Entry), Err(CopyError::Stale));
        }
        for range in [0..1, 2..4, 5..9, 6..usize::MAX] {
            let mut invalid = hit.clone();
            invalid.matched_bytes = Some(range);
            assert_eq!(extract(&cache, &invalid, Match), Err(CopyError::Stale));
        }
    }

    #[test]
    fn only_the_requested_payload_is_checked_for_unsafe_characters() {
        for ch in ['\r', '\u{1b}', '\u{85}', '\u{202e}', '\u{fffd}'] {
            let cache = [CachedBlockSearchZone::new(
                2,
                None,
                Some(format!("ok{ch}end")),
            )];
            let hit = search_blocks(&cache, "ok").hits.remove(0);
            assert_eq!(extract(&cache, &hit, Entry), Err(CopyError::Unsafe));
            assert_eq!(extract(&cache, &hit, Match), Ok("ok"));
            let regex = BlockSearchOptions {
                regex: true,
                ..Default::default()
            };
            let all = search_blocks_with_options(&cache, ".+", regex).unwrap();
            assert_eq!(extract(&cache, &all.hits[0], Match), Err(CopyError::Unsafe));
        }
    }

    #[test]
    fn exact_byte_limit_allows_full_copy_and_one_extra_byte_only_blocks_entry() {
        let line = format!("{}界", "x".repeat(MAX_COPY_BYTES - 3));
        let cache = [CachedBlockSearchZone::new(
            7,
            None,
            Some(format!("{line}\n{line}!")),
        )];
        let hits = search_blocks(&cache, "界").hits;
        assert_eq!(extract(&cache, &hits[0], Entry), Ok(line.as_str()));
        assert_eq!(extract(&cache, &hits[1], Entry), Err(CopyError::TooLarge));
        assert_eq!(extract(&cache, &hits[1], Match), Ok("界"));
    }
}
