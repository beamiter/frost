//! Shared vector paths painted by Iced, independent of glyph fallback fonts.
use iced::widget::canvas::{self, Canvas, Geometry, Path, Stroke};
use iced::{Color, Element, Point, Rectangle};
pub(crate) use jterm_core::reference_icons::Icon;

type Strokes = &'static [&'static [(f32, f32)]];

/// Frost-only strokes for shell controls the shared icon set does not have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LocalIcon {
    Sparkle,
    ChevronRight,
    Sliders,
}
impl LocalIcon {
    const fn paths(self) -> Strokes {
        match self {
            Self::Sparkle => &[
                &[
                    (11., 3.),
                    (12.8, 9.2),
                    (19., 11.),
                    (12.8, 12.8),
                    (11., 19.),
                    (9.2, 12.8),
                    (3., 11.),
                    (9.2, 9.2),
                    (11., 3.),
                ],
                &[(18.5, 15.), (18.5, 21.)],
                &[(15.5, 18.), (21.5, 18.)],
            ],
            Self::ChevronRight => &[&[(9., 6.), (15., 12.), (9., 18.)]],
            Self::Sliders => &[
                &[(4., 8.), (20., 8.)],
                &[(4., 16.), (20., 16.)],
                &[(9., 5.), (9., 11.)],
                &[(15., 13.), (15., 19.)],
            ],
        }
    }
}

struct Glyph {
    paths: Strokes,
    color: Color,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GlyphKey {
    paths: usize,
    path_count: usize,
    color: [u32; 4],
}

#[derive(Default)]
struct GlyphState {
    cache: canvas::Cache,
    key: std::cell::Cell<Option<GlyphKey>>,
}

impl Glyph {
    fn cache_key(&self) -> GlyphKey {
        GlyphKey {
            paths: self.paths.as_ptr() as usize,
            path_count: self.paths.len(),
            color: [
                self.color.r.to_bits(),
                self.color.g.to_bits(),
                self.color.b.to_bits(),
                self.color.a.to_bits(),
            ],
        }
    }
}
impl<Message> canvas::Program<Message> for Glyph {
    type State = GlyphState;
    fn draw(
        &self,
        state: &GlyphState,
        renderer: &iced::Renderer,
        _: &iced::Theme,
        bounds: Rectangle,
        _: iced::mouse::Cursor,
    ) -> Vec<Geometry> {
        let key = self.cache_key();
        if state.key.replace(Some(key)) != Some(key) {
            state.cache.clear();
        }
        let geometry = state.cache.draw(renderer, bounds.size(), |frame| {
            let scale = bounds.width.min(bounds.height) / 24.0;
            // Snap vertices to pixel centres so thin axis-aligned strokes (the
            // vertical bar of "+", box edges) stay crisp at small sizes.
            let snap = |value: f32| ((value * scale) - 0.5).round() + 0.5;
            for points in self.paths {
                let path = Path::new(|builder| {
                    if let Some((x, y)) = points.first() {
                        builder.move_to(Point::new(snap(*x), snap(*y)));
                        for (x, y) in &points[1..] {
                            builder.line_to(Point::new(snap(*x), snap(*y)));
                        }
                    }
                });
                frame.stroke(
                    &path,
                    Stroke::default()
                        .with_color(self.color)
                        .with_width((1.5 * scale).max(1.25))
                        .with_line_cap(canvas::LineCap::Round)
                        .with_line_join(canvas::LineJoin::Round),
                );
            }
        });
        vec![geometry]
    }
}
pub(crate) fn icon<'a, Message: 'a>(value: Icon, color: Color, size: f32) -> Element<'a, Message> {
    Canvas::new(Glyph {
        paths: value.paths(),
        color,
    })
    .width(size)
    .height(size)
    .into()
}
pub(crate) fn local_icon<'a, Message: 'a>(
    value: LocalIcon,
    color: Color,
    size: f32,
) -> Element<'a, Message> {
    Canvas::new(Glyph {
        paths: value.paths(),
        color,
    })
    .width(size)
    .height(size)
    .into()
}

/// Native image handles are stable, so shipped PNG identities decode once.
pub(crate) fn identity<'a, Message: 'a>(product: &str, size: f32) -> Element<'a, Message> {
    static HANDLES: once_cell::sync::Lazy<[iced::widget::image::Handle; 4]> =
        once_cell::sync::Lazy::new(|| {
            ["anvil", "forge", "ember", "frost"].map(|name| {
                let rgba = image::load_from_memory(
                    jterm_core::reference_identity::png(name).expect("shared product identity"),
                )
                .expect("valid shipped product PNG")
                .into_rgba8();
                let (width, height) = rgba.dimensions();
                iced::widget::image::Handle::from_rgba(width, height, rgba.into_raw())
            })
        });
    let index = ["anvil", "forge", "ember", "frost"]
        .iter()
        .position(|name| product.eq_ignore_ascii_case(name))
        .unwrap_or(3);
    iced::widget::image(HANDLES[index].clone())
        .width(size)
        .height(size)
        .content_fit(iced::ContentFit::Contain)
        .into()
}

#[cfg(test)]
mod glyph_cache_tests {
    use super::*;
    use iced::{Size, Vector};
    use std::sync::Arc;

    fn renderer() -> iced::Renderer {
        iced::Renderer::Secondary(iced_tiny_skia::Renderer::new(
            iced::Font::MONOSPACE,
            14.0.into(),
        ))
    }

    fn geometry(
        glyph: &Glyph,
        state: &GlyphState,
        renderer: &iced::Renderer,
        bounds: Rectangle,
    ) -> iced_tiny_skia::geometry::Cache {
        let geometry = <Glyph as canvas::Program<()>>::draw(
            glyph,
            state,
            renderer,
            &iced::Theme::Dark,
            bounds,
            iced::mouse::Cursor::Unavailable,
        )
        .pop()
        .expect("one icon geometry");
        let Geometry::<iced::Renderer>::Secondary(iced_tiny_skia::Geometry::Cache(cache)) =
            geometry
        else {
            panic!("software icons must use cached geometry");
        };
        cache
    }

    fn layer(cache: &iced_tiny_skia::geometry::Cache, position: Vector) -> iced_tiny_skia::Layer {
        use iced_tiny_skia::core::Renderer as _;
        use iced_tiny_skia::graphics::geometry::Renderer as _;
        let mut renderer = iced_tiny_skia::Renderer::new(iced::Font::MONOSPACE, 14.0.into());
        renderer.reset(Rectangle::with_size(Size::new(100.0, 100.0)));
        renderer.with_translation(position, |renderer| {
            renderer.draw_geometry(iced_tiny_skia::Geometry::Cache(cache.clone()));
        });
        renderer.layers().last().expect("icon layer").clone()
    }

    #[test]
    fn static_icon_survives_view_replacement_without_damage_and_moves_with_its_transform() {
        let renderer = renderer();
        let state = GlyphState::default();
        let glyph = Glyph {
            paths: LocalIcon::Sliders.paths(),
            color: Color::WHITE,
        };
        let bounds = Rectangle::with_size(Size::new(24.0, 24.0));
        let first = geometry(&glyph, &state, &renderer, bounds);
        let replacement = Glyph {
            paths: LocalIcon::Sliders.paths(),
            color: Color::WHITE,
        };
        let second = geometry(&replacement, &state, &renderer, bounds);
        assert!(Arc::ptr_eq(&first.primitives, &second.primitives));
        let initial = layer(&first, Vector::ZERO);
        let unchanged = layer(&second, Vector::ZERO);
        assert!(iced_tiny_skia::Layer::damage(&initial, &unchanged).is_empty());

        let moved_bounds = Rectangle::new(Point::new(40.0, 12.0), bounds.size());
        let moved = geometry(&replacement, &state, &renderer, moved_bounds);
        assert!(
            Arc::ptr_eq(&second.primitives, &moved.primitives),
            "position belongs to the canvas transform"
        );
        let translated = layer(&moved, Vector::new(40.0, 12.0));
        let damage = iced_tiny_skia::Layer::damage(&initial, &translated);
        assert!(
            !damage.is_empty(),
            "stable cached geometry must still invalidate after movement"
        );
        assert!(damage.iter().any(|area| area.intersects(&bounds)));
        assert!(damage.iter().any(|area| area.intersects(&moved_bounds)));
    }

    #[test]
    fn icon_cache_invalidates_for_path_rgba_size_and_same_position_replacement() {
        let renderer = renderer();
        let state = GlyphState::default();
        let bounds = Rectangle::with_size(Size::new(24.0, 24.0));
        let original = Glyph {
            paths: LocalIcon::ChevronRight.paths(),
            color: Color::from_rgba(0.1, 0.2, 0.3, 0.4),
        };
        let first = geometry(&original, &state, &renderer, bounds);
        let mut previous = first.clone();
        for color in [
            Color::from_rgba(0.5, 0.2, 0.3, 0.4),
            Color::from_rgba(0.5, 0.6, 0.3, 0.4),
            Color::from_rgba(0.5, 0.6, 0.7, 0.4),
            Color::from_rgba(0.5, 0.6, 0.7, 0.8),
        ] {
            let changed = Glyph {
                paths: original.paths,
                color,
            };
            let next = geometry(&changed, &state, &renderer, bounds);
            assert!(!Arc::ptr_eq(&previous.primitives, &next.primitives));
            assert!(!iced_tiny_skia::Layer::damage(
                &layer(&previous, Vector::ZERO),
                &layer(&next, Vector::ZERO)
            )
            .is_empty());
            previous = next;
        }
        let replaced = Glyph {
            paths: LocalIcon::Sliders.paths(),
            color: original.color,
        };
        let replacement = geometry(&replaced, &state, &renderer, bounds);
        assert!(!Arc::ptr_eq(&previous.primitives, &replacement.primitives));
        let resized_bounds = Rectangle::with_size(Size::new(31.5, 29.25));
        let resized = geometry(&replaced, &state, &renderer, resized_bounds);
        assert!(!Arc::ptr_eq(&replacement.primitives, &resized.primitives));
        assert_eq!(
            resized.clip_bounds,
            Rectangle::with_size(resized_bounds.size())
        );
        let restored = geometry(&original, &state, &renderer, bounds);
        assert!(!Arc::ptr_eq(&resized.primitives, &restored.primitives));
        assert_eq!(restored.clip_bounds, first.clip_bounds);
        let warmed = geometry(&original, &state, &renderer, bounds);
        assert!(Arc::ptr_eq(&restored.primitives, &warmed.primitives));
    }
}
