//! Stable rich text chunks with one measured reveal target.

use crate::comparison_context::Change;
use crate::theme::{Theme, ThemeExt};
use iced::widget::{container, rich_text, stack, text, Column, Space};
use iced::{Color, Element, Font, Length, Padding};

pub(crate) const SELECTED_ID: &str = "block-comparison-selected-change";

struct Palette {
    text: Color,
    removed: Color,
    added: Color,
    marker: Color,
    highlight: Color,
}

impl Palette {
    fn new(theme: &Theme) -> Self {
        let bg = theme.terminal_background();
        let dark = Color::WHITE.relative_contrast(bg) > Color::BLACK.relative_contrast(bg);
        let (removed, added, marker, highlight) = if dark {
            (
                [255, 154, 165],
                [117, 226, 178],
                [132, 193, 255],
                [32, 52, 75],
            )
        } else {
            ([157, 32, 55], [0, 100, 63], [24, 88, 166], [221, 236, 253])
        };
        // Keep the edit hues independent of custom ANSI palettes, which can
        // map both red and green to the same color. Adapt to mid-tone papers.
        let readable = |color| {
            let ink = if dark { Color::WHITE } else { Color::BLACK };
            [0.0, 0.35, 0.65, 0.9]
                .into_iter()
                .map(|t| crate::blend(color, ink, t))
                .find(|candidate| candidate.relative_contrast(bg) >= 4.5)
                .unwrap_or(ink)
        };
        Self {
            text: readable(theme.terminal_foreground()),
            removed: readable(Theme::rgb_to_color32(removed)),
            added: readable(Theme::rgb_to_color32(added)),
            marker: readable(Theme::rgb_to_color32(marker)),
            highlight: Theme::rgb_to_color32(highlight),
        }
    }
}

type Sections<'a> = [Vec<text::Span<'a>>; 3];
const CHUNK_CHANGES: usize = 32;
const CHUNK_BYTES: usize = 24 * 1024;

/// Borrow whole runs, including their line terminators. Cosmic Text's rich
/// paragraphs treat a final LF as terminating the last row. No spacer is needed.
fn sections<'a>(
    report: &'a str,
    changes: &[Change],
    selected: Option<usize>,
    palette: &Palette,
) -> Option<Vec<Sections<'a>>> {
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut parts = Sections::default();
    let mut part = 0;
    let mut offset = 0;
    for index in 0..=changes.len() {
        let change = changes.get(index);
        let end = change.map_or(report.len(), |c| c.removed.start);
        let context = report.get(offset..end)?;
        // All outer boundaries depend only on the report. Moving the target
        // reshapes at most its previous and new chunks, even across F7 jumps.
        if offset > start
            && (end - start > CHUNK_BYTES || (change.is_some() && index % CHUNK_CHANGES == 0))
        {
            chunks.push(std::mem::take(&mut parts));
            start = offset;
            part = 0;
        }
        if !context.is_empty() {
            parts[part].push(text::Span::new(context));
        }
        let Some(change) = change else { break };
        if change.removed.end != change.added.start {
            return None;
        }
        // Keep even an oversized replacement together. A long context run
        // can stand on its own, separate from the changes on either side.
        if end > start && change.added.end.saturating_sub(start) > CHUNK_BYTES {
            chunks.push(std::mem::take(&mut parts));
            start = end;
            part = 0;
        }
        let current = selected == Some(index);
        if current {
            part = 1;
        }
        for (range, color) in [
            (&change.removed, palette.removed),
            (&change.added, palette.added),
        ] {
            let run = report.get(range.clone())?;
            if !run.is_empty() {
                parts[part].push(text::Span::new(run).color(color));
            }
        }
        offset = change.added.end;
        // A clipped edit can end mid-line. Its LF belongs to the limit
        // notice, so keep that LF here to avoid inserting a blank row.
        if !report[..offset].ends_with('\n') && report[offset..].starts_with('\n') {
            parts[part].push(text::Span::new(&report[offset..offset + 1]));
            offset += 1;
        }
        if current {
            part = 2;
        }
    }
    chunks.push(parts);
    Some(chunks)
}

pub(crate) fn view<'a, Message: 'a>(
    report: &'a str,
    changes: &[Change],
    selected: Option<usize>,
    theme: &Theme,
    font_size: f32,
) -> Element<'a, Message> {
    let palette = Palette::new(theme);
    let chunks = sections(report, changes, selected, &palette)
        .unwrap_or_else(|| vec![[vec![text::Span::new(report)], vec![], vec![]]]);
    // Iced retains each inner column by position. A selected chunk can grow
    // from one to three paragraphs without shifting any later widget state.
    Column::with_children(
        chunks
            .into_iter()
            .map(|parts| chunk(parts, &palette, font_size)),
    )
    .width(Length::Fill)
    .into()
}

fn chunk<'a, Message: 'a>(
    parts: Sections<'a>,
    palette: &Palette,
    font_size: f32,
) -> Element<'a, Message> {
    let mut column = Column::with_capacity(3).width(Length::Fill);
    for (index, spans) in parts.into_iter().enumerate() {
        if spans.is_empty() {
            continue;
        }
        let body = rich_text(spans)
            .font(Font::MONOSPACE)
            .size(font_size)
            .color(palette.text)
            .wrapping(text::Wrapping::WordOrGlyph)
            .width(Length::Fill);
        // Reserve the same gutter everywhere so moving the cursor cannot
        // rewrap long lines. The marker follows the measured paragraph height.
        let body = container(body).padding(Padding {
            left: 7.0,
            ..Padding::ZERO
        });
        if index == 1 {
            let (line, highlight) = (palette.marker, palette.highlight);
            let marker = container(Space::new().width(3).height(Length::Fill))
                .style(move |_| container::background(line));
            column = column.push(
                container(stack![body, marker])
                    .id(SELECTED_ID)
                    .style(move |_| container::background(highlight)),
            );
        } else {
            column = column.push(body);
        }
    }
    column.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::comparison_context::analyze;
    use cosmic_text::{Attrs, Buffer, Metrics, Shaping};
    use std::borrow::Cow;

    static DIFF: &str = "--- Earlier retained output\n+++ Later retained output\n@@ -1,4 +1,4 @@\n-旧\n+新\n same\n-gone\n same\n+last\n\\ No newline at end of compared text\n";

    // Exercise the same paragraph splitting as the Iced rich text renderer.
    fn rows(spans: &[text::Span<'_>]) -> usize {
        let mut buffer = Buffer::new_empty(Metrics::new(14.0, 18.0));
        buffer.set_rich_text(
            spans.iter().map(|span| (span.text.as_ref(), Attrs::new())),
            &Attrs::new(),
            Shaping::Advanced,
            None,
        );
        buffer.lines.len()
    }

    #[test]
    fn moving_between_changes_preserves_borrowed_content_and_line_count() {
        let changes = analyze(DIFF).unwrap().full;
        let theme = Theme::default();
        let colors = Palette::new(&theme);
        for selected in [None, Some(0), Some(1), Some(2), Some(99)] {
            let chunks = sections(DIFF, &changes, selected, &colors).unwrap();
            let parts = &chunks[0];
            let mut offset = 0;
            for span in parts.iter().flatten() {
                assert!(matches!(span.text, Cow::Borrowed(_)));
                assert_eq!(span.text.as_ptr(), DIFF[offset..].as_ptr());
                offset += span.text.len();
            }
            assert_eq!(offset, DIFF.len());
            assert_eq!(
                parts
                    .iter()
                    .filter(|p| !p.is_empty())
                    .map(|p| rows(p))
                    .sum::<usize>(),
                DIFF.lines().count()
            );
            let target = &parts[1];
            match selected {
                Some(0) => {
                    assert_eq!(target[0].color, Some(colors.removed));
                    assert_eq!(target[1].color, Some(colors.added));
                }
                Some(1) => assert_eq!(target[0].text, "-gone\n"),
                Some(2) => assert!(target[0].text.ends_with("at end of compared text\n")),
                _ => assert!(target.is_empty()),
            }
        }
    }

    #[test]
    fn navigating_only_repartitions_the_old_and_new_target_chunks() {
        let report = format!(
            "--- Earlier retained output\n+++ Later retained output\n@@ -1,200 +1,200 @@\n{}",
            "-old\n+new\n unchanged\n".repeat(100)
        );
        let changes = analyze(&report).unwrap().full;
        let colors = Palette::new(&Theme::default());
        let first = sections(&report, &changes, Some(0), &colors).unwrap();
        let last = sections(&report, &changes, Some(99), &colors).unwrap();
        assert_eq!(first.len(), 4);
        assert_eq!(first[1..3], last[1..3]);
        for chunks in [first, last] {
            assert_eq!(chunks.iter().filter(|p| !p[1].is_empty()).count(), 1);
            let parts = chunks.iter().flatten().filter(|p| !p.is_empty());
            assert_eq!(
                parts.map(|p| rows(p)).sum::<usize>(),
                report.lines().count()
            );
        }

        let oversized = DIFF.replace("旧", &"x".repeat(CHUNK_BYTES));
        let changes = analyze(&oversized).unwrap().full;
        let chunks = sections(&oversized, &changes, Some(0), &colors).unwrap();
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[1][1].len(), 2);
        assert_eq!(chunks[1][1][1].text, "+新\n");
    }

    #[test]
    fn reveal_targets_only_the_wrapped_change_without_reflowing_the_report() {
        use iced::advanced::{
            layout,
            widget::{Id, Operation, Tree},
            Layout,
        };
        use iced::{Rectangle, Size};

        struct Target(Option<Rectangle>);
        impl Operation for Target {
            fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
                visit(self);
            }

            fn container(&mut self, id: Option<&Id>, bounds: Rectangle) {
                if id == Some(&Id::new(SELECTED_ID)) {
                    assert!(self.0.replace(bounds).is_none());
                }
            }
        }

        let report = DIFF.replace("-旧", &format!("-{}", "x".repeat(256)));
        let changes = analyze(&report).unwrap().full;
        let renderer = iced::Renderer::Secondary(crate::test_renderer::software_renderer());
        let measure = |selected| {
            let mut body = view::<()>(&report, &changes, selected, &Theme::default(), 16.0);
            let mut tree = Tree::new(body.as_widget());
            let limits = layout::Limits::new(Size::ZERO, Size::new(180.0, f32::INFINITY));
            let node = body.as_widget_mut().layout(&mut tree, &renderer, &limits);
            assert!(node.children().len() <= 3);
            let mut target = Target(None);
            body.as_widget_mut()
                .operate(&mut tree, Layout::new(&node), &renderer, &mut target);
            (node.size().height, target.0)
        };
        let (height, None) = measure(None) else {
            panic!("unexpected target")
        };
        let (first_height, first) = measure(Some(0));
        let (last_height, last) = measure(Some(2));
        let first = first.unwrap();
        let last = last.unwrap();
        assert!(first.y > 0.0 && first.height > 2.0 * 16.0 * 1.5);
        assert!(last.y > first.y + first.height);
        assert!((height - first_height).abs() < 3.0);
        assert!((height - last_height).abs() < 3.0);
    }

    #[test]
    fn clipped_final_change_does_not_push_the_notice_down_an_extra_row() {
        let report = "--- Earlier retained output\n+++ Later retained output\n@@ -1,1 +1,1 @@\n-cut\n[Comparison display clipped; counts describe the bounded input, not only the lines shown.]\n";
        let changes = analyze(report).unwrap().full;
        let colors = Palette::new(&Theme::default());
        let [before, current, after] = sections(report, &changes, Some(0), &colors)
            .unwrap()
            .pop()
            .unwrap();
        assert!(after[0].text.starts_with("[Comparison display clipped"));
        assert_eq!(
            rows(&before) + rows(&current) + rows(&after),
            report.lines().count()
        );
    }

    #[test]
    fn terminal_paper_drives_contrast_even_when_custom_ansi_colors_match() {
        for mut theme in [Theme::default(), Theme::builtin_light()] {
            let bg = theme.terminal_background();
            theme.terminal.ansi_colors.fill(theme.terminal.background);
            theme.terminal.foreground = theme.terminal.background;
            let colors = Palette::new(&theme);
            assert_ne!(colors.removed, colors.added);
            assert!(colors.text.relative_contrast(bg) >= 4.5);
            for ink in [colors.removed, colors.added, colors.marker] {
                assert!(ink.relative_contrast(bg) >= 4.5);
                assert!(ink.relative_contrast(colors.highlight) >= 4.5);
            }
        }
    }
}
