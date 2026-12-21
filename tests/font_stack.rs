//! Exercise the exact shaper shared with Iced, not a substitute width model.
use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping};

#[test]
fn measurement_and_iced_use_identical_buffer_types() {
    fn renderer_buffer(buffer: &iced::advanced::graphics::text::cosmic_text::Buffer) -> &Buffer {
        buffer
    }
    let mut fonts = FontSystem::new();
    let buffer = Buffer::new(&mut fonts, Metrics::new(16.0, 20.0));
    assert!(std::ptr::eq(&buffer, renderer_buffer(&buffer)));
}

#[test]
fn unicode_layout_scales_without_changing_cluster_boundaries() {
    let mut fonts = FontSystem::new();
    assert!(
        fonts.db().faces().next().is_some(),
        "install fonts-dejavu-core and fonts-noto-cjk"
    );
    for text in [
        "ASCII grid",
        "中文界Ａ",
        "e\u{301}o\u{308}",
        "A界e\u{301}Ｂ",
    ] {
        for font_size in [12.0, 20.0, 32.0] {
            let mut reference = None;
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let size = font_size * scale;
                let mut buffer = Buffer::new(&mut fonts, Metrics::new(size, size * 1.2));
                buffer.set_size(Some(4096.0), Some(size * 2.0));
                buffer.set_text(
                    text,
                    &Attrs::new().family(Family::Monospace),
                    Shaping::Advanced,
                    None,
                );
                buffer.shape_until_scroll(&mut fonts, false);
                let runs: Vec<_> = buffer.layout_runs().collect();
                assert_eq!(runs.len(), 1, "{text:?} at {size}");
                let glyphs: Vec<_> = runs[0]
                    .glyphs
                    .iter()
                    .map(|g| {
                        assert_ne!(
                            g.glyph_id, 0,
                            "missing glyph for {text:?}; install fonts-noto-cjk"
                        );
                        assert!(text.is_char_boundary(g.start) && text.is_char_boundary(g.end));
                        (g.start, g.end, g.x / scale, g.w / scale)
                    })
                    .collect();
                if let Some(ref baseline) = reference {
                    let baseline: &Vec<(usize, usize, f32, f32)> = baseline;
                    assert_eq!(baseline.len(), glyphs.len());
                    for (a, b) in baseline.iter().zip(&glyphs) {
                        assert_eq!((a.0, a.1), (b.0, b.1));
                        assert!((a.2 - b.2).abs() < 0.02 && (a.3 - b.3).abs() < 0.02);
                    }
                } else {
                    reference = Some(glyphs);
                }
            }
        }
    }
}

#[test]
fn dirs_seven_retains_path_api_types() {
    let _: [fn() -> Option<std::path::PathBuf>; 5] = [
        dirs::home_dir,
        dirs::config_dir,
        dirs::data_dir,
        dirs::data_local_dir,
        dirs::state_dir,
    ];
}

#[test]
fn editor_content_round_trips_a_128_kib_word_without_soft_break_characters() {
    use iced::widget::text_editor::{Action, Content, Edit};
    let word = "a".repeat(128 * 1024);
    let mut input: Content = Content::with_text(&word);
    assert_eq!(input.line_count(), 1);
    assert_eq!(input.text(), word);
    input.perform(Action::SelectAll);
    assert_eq!(input.selection().as_deref(), Some(word.as_str()));
    let replacement = "中文\r\n界 e\u{301}\n";
    input.perform(Action::Edit(Edit::Paste(replacement.to_owned().into())));
    assert_eq!(input.text(), replacement);
}

#[test]
fn editor_reflows_long_pastes_and_restores_kerning_after_splitting() {
    use iced::advanced::graphics::text::Editor;
    use iced::advanced::text::{highlighter, Editor as _, LineHeight, Wrapping};
    use iced::widget::text_editor::{Action, Cursor, Edit, Position, Selection};
    use iced::{Font, Pixels, Size};

    let reflow = |editor: &mut Editor, font| {
        editor.update(
            Size::new(400., 240.),
            font,
            Pixels(14.),
            LineHeight::default(),
            Wrapping::WordOrGlyph,
            &mut highlighter::PlainText,
        );
        assert!(matches!(editor.selection(), Selection::Caret(_)));
    };
    let word = "a".repeat(80_000);
    let mut editor = Editor::with_text("");
    let paste = format!("中文\r\n{word}\n尾");
    editor.perform(Action::Edit(Edit::Paste(paste.into())));
    for font in [Font::DEFAULT, Font::MONOSPACE, Font::DEFAULT] {
        reflow(&mut editor, font);
        assert_eq!(editor.cursor().position.line, 2);
        let line = &editor.buffer().lines[1];
        assert_eq!(line.text(), word);
        assert!(line.layout_opt().unwrap().len() > 1);
        let attrs = line.attrs_list().defaults();
        assert!(attrs
            .font_features
            .features
            .iter()
            .any(|f| { f.tag == cosmic_text::FeatureTag::KERNING && f.value == 0 }));
    }
    editor.move_to(Cursor {
        position: Position {
            line: 1,
            column: 40_000,
        },
        selection: None,
    });
    editor.perform(Action::Edit(Edit::Enter));
    reflow(&mut editor, Font::DEFAULT);
    assert_eq!(editor.line_count(), 4);
    for line in &editor.buffer().lines {
        assert!(line
            .attrs_list()
            .defaults()
            .font_features
            .features
            .is_empty());
    }
    editor.perform(Action::Edit(Edit::Backspace));
    reflow(&mut editor, Font::DEFAULT);
    assert_eq!(editor.line_count(), 3);
    assert_eq!(editor.line(1).unwrap().text, word.as_str());
}

#[test]
fn highlighting_a_wrapped_word_keeps_the_offscreen_caret_and_highlight() {
    use iced::advanced::graphics::text::Editor;
    use iced::advanced::text::{highlighter, Editor as _, LineHeight, Wrapping};
    use iced::widget::text_editor::{Action, Selection};
    use iced::{Color, Font, Pixels, Size};

    struct FullLine;
    impl highlighter::Highlighter for FullLine {
        type Settings = ();
        type Highlight = ();
        type Iterator<'a> = std::iter::Once<(std::ops::Range<usize>, ())>;
        fn new(_: &()) -> Self {
            Self
        }
        fn update(&mut self, _: &()) {}
        fn change_line(&mut self, _: usize) {}
        fn current_line(&self) -> usize {
            0
        }
        fn highlight_line(&mut self, line: &str) -> Self::Iterator<'_> {
            std::iter::once((0..line.len(), ()))
        }
    }

    let mut editor = Editor::with_text(&format!("中文\n{}\n尾", "a".repeat(70_000)));
    let reflow = |editor: &mut Editor| {
        editor.update(
            Size::new(400., 240.),
            Font::DEFAULT,
            Pixels(14.),
            LineHeight::default(),
            Wrapping::WordOrGlyph,
            &mut FullLine,
        );
    };
    reflow(&mut editor);
    editor.perform(Action::Scroll { lines: 100 });
    reflow(&mut editor);
    let scroll = editor.buffer().scroll();
    assert!(scroll.line > editor.cursor().position.line);
    editor.highlight(Font::DEFAULT, &mut FullLine, |_| highlighter::Format {
        color: Some(Color::WHITE),
        font: Some(Font::DEFAULT),
    });
    assert!(matches!(editor.selection(), Selection::Caret(_)));
    assert_eq!(editor.buffer().scroll(), scroll);
    let span = editor.buffer().lines[1].attrs_list().get_span(0);
    assert!(span.color_opt.is_some());
    assert!(span
        .font_features
        .features
        .iter()
        .any(|f| { f.tag == cosmic_text::FeatureTag::KERNING && f.value == 0 }));
}

#[test]
fn iced_cache_and_paragraph_flush_lazy_layout_before_reading() {
    use iced::advanced::graphics::text::{cache, Cache, Paragraph};
    use iced::advanced::text::{self, Paragraph as _, Text};
    use iced::{alignment, Font, Pixels, Size};
    let mut fonts = FontSystem::new();
    let mut cache = Cache::new();
    for size in [12.0, 20.0, 32.0] {
        let (_, entry) = cache.allocate(
            &mut fonts,
            cache::Key {
                content: "界 e\u{301} Ａ",
                size,
                line_height: size * 1.2,
                font: Font::MONOSPACE,
                bounds: Size::new(600.0, 100.0),
                shaping: text::Shaping::Advanced,
                align_x: text::Alignment::Left,
            },
        );
        assert!(entry.min_bounds.width > 0.0);
        assert_eq!(entry.buffer.layout_runs().count(), 1);
        let mut paragraph = Paragraph::with_text(Text {
            content: "hello world hello world",
            bounds: Size::new(600.0, 200.0),
            size: Pixels(size),
            line_height: text::LineHeight::Absolute(Pixels(size * 1.2)),
            font: Font::MONOSPACE,
            align_x: text::Alignment::Center,
            align_y: alignment::Vertical::Top,
            shaping: text::Shaping::Advanced,
            wrapping: text::Wrapping::Word,
        });
        assert_eq!(paragraph.buffer().layout_runs().count(), 1);
        paragraph.resize(Size::new(70.0, 500.0));
        assert!(paragraph.buffer().layout_runs().count() > 1);
        assert!(paragraph.min_bounds().width > 0.0);
        paragraph.resize(Size::new(600.0, 200.0));
        assert_eq!(paragraph.buffer().layout_runs().count(), 1);
    }
}
