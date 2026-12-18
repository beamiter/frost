//! Real software pixels: partial shadow repaint must have the same result as
//! clearing and painting the entire scene. No window, display or GPU is used.
use super::*;
use crate::core::{Border, Font, Pixels, Point, Renderer as _, Shadow};
use crate::graphics::Viewport;
use crate::{Layer, Renderer};

const WIDTH: f32 = 64.0;
const HEIGHT: f32 = 48.0;

fn bounds() -> Rectangle {
    Rectangle::with_size(Size::new(WIDTH, HEIGHT))
}

fn background() -> Color {
    Color::from_rgba(0.03, 0.06, 0.11, 0.35)
}

fn quad() -> Quad {
    Quad {
        bounds: Rectangle::new(Point::new(18.0, 14.0), Size::new(28.0, 22.0)),
        border: Border {
            radius: 5.0.into(),
            ..Border::default()
        },
        shadow: Shadow {
            color: Color::from_rgba8(71, 115, 255, 0.16),
            offset: Vector::new(-9.0, -6.0),
            blur_radius: 10.0,
        },
        ..Quad::default()
    }
}

fn fill() -> Background {
    Background::Color(Color::from_rgba(0.09, 0.16, 0.28, 0.45))
}

fn scene(quads: &[Quad], clip: Rectangle) -> Renderer {
    let mut renderer = Renderer::new(Font::MONOSPACE, Pixels(14.0));
    renderer.reset(bounds());
    renderer.with_layer(clip, |renderer| {
        for quad in quads {
            renderer.fill_quad(*quad, fill());
        }
    });
    renderer
}

fn empty_pixels(scale: f32) -> Vec<u8> {
    vec![0; (WIDTH * scale) as usize * (HEIGHT * scale) as usize * 4]
}

fn draw(
    renderer: &mut Renderer,
    pixels: &mut [u8],
    scale: f32,
    damage: &[Rectangle],
) {
    let width = (WIDTH * scale) as u32;
    let height = (HEIGHT * scale) as u32;
    let viewport =
        Viewport::with_physical_size(Size::new(width, height), scale);
    let mut mask = tiny_skia::Mask::new(width, height).unwrap();
    renderer.draw(
        &mut tiny_skia::PixmapMut::from_bytes(pixels, width, height).unwrap(),
        &mut mask,
        &viewport,
        damage,
        background(),
    );
}

fn full(renderer: &mut Renderer, scale: f32) -> Vec<u8> {
    let mut pixels = empty_pixels(scale);
    draw(renderer, &mut pixels, scale, &[bounds()]);
    pixels
}

#[test]
fn shadow_damage_sparse_replay_never_accumulates_or_writes_outside_clip() {
    let clip = Rectangle::new(Point::new(8.0, 8.0), Size::new(40.0, 28.0));
    let damage = Rectangle::new(Point::new(24.0, 20.0), Size::new(8.0, 8.0));
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let mut renderer = scene(&[quad()], clip);
        let expected = full(&mut renderer, scale);
        let plain = full(&mut scene(&[], bounds()), scale);
        let width = (WIDTH * scale) as usize;
        let height = (HEIGHT * scale) as usize;
        for y in 0..height {
            for x in 0..width {
                if x < (clip.x * scale) as usize
                    || x >= ((clip.x + clip.width) * scale) as usize
                    || y < (clip.y * scale) as usize
                    || y >= ((clip.y + clip.height) * scale) as usize
                {
                    let at = (y * width + x) * 4;
                    assert_eq!(
                        &expected[at..at + 4],
                        &plain[at..at + 4],
                        "shadow escaped its layer at DPR{scale}"
                    );
                }
            }
        }
        let mut partial = expected.clone();
        for _ in 0..40 {
            draw(&mut renderer, &mut partial, scale, &[damage]);
            assert_eq!(
                partial, expected,
                "unchanged scene accumulated outside sparse damage at DPR{scale}"
            );
        }
    }
}

#[test]
fn shadow_damage_repaints_a_region_intersecting_only_shadow() {
    let mut quad = quad();
    quad.bounds = Rectangle::new(Point::new(26.0, 14.0), Size::new(18.0, 20.0));
    quad.shadow.offset = Vector::new(-12.0, 0.0);
    let damage = Rectangle::new(Point::new(8.0, 18.0), Size::new(6.0, 10.0));
    assert!(!quad.bounds.intersects(&damage));
    for scale in [1.0, 1.5] {
        let mut renderer = scene(&[quad], bounds());
        let expected = full(&mut renderer, scale);
        let plain = full(&mut scene(&[], bounds()), scale);
        let mut actual = plain.clone();
        draw(&mut renderer, &mut actual, scale, &[damage]);
        let width = (WIDTH * scale) as usize;
        let height = (HEIGHT * scale) as usize;
        let mut positive_pixels = 0;
        for y in 0..height {
            for x in 0..width {
                let at = (y * width + x) * 4;
                let inside = x >= (damage.x * scale) as usize
                    && x < ((damage.x + damage.width) * scale) as usize
                    && y >= (damage.y * scale) as usize
                    && y < ((damage.y + damage.height) * scale) as usize;
                let reference = if inside { &expected } else { &plain };
                assert_eq!(
                    &actual[at..at + 4],
                    &reference[at..at + 4],
                    "shadow-only intersection or clip failed at DPR{scale}"
                );
                if inside && expected[at..at + 4] != plain[at..at + 4] {
                    positive_pixels += 1;
                }
            }
        }
        assert!(
            positive_pixels > 0,
            "the shadow-only fixture must paint real pixels"
        );
    }
}

#[test]
fn shadow_damage_move_and_remove_restore_all_painted_pixels() {
    let original = quad();
    let mut moved = original;
    moved.bounds.x += 6.0;
    moved.bounds.y += 3.0;
    moved.shadow.offset = Vector::new(4.0, 3.0);
    for current in [None, Some(moved)] {
        let previous_layer = Layer {
            bounds: bounds(),
            quads: vec![(original, fill())],
            ..Layer::default()
        };
        let current_quads: Vec<_> = current.into_iter().collect();
        let current_layer = Layer {
            bounds: bounds(),
            quads: current_quads
                .iter()
                .copied()
                .map(|quad| (quad, fill()))
                .collect(),
            ..Layer::default()
        };
        let damage = Layer::damage(&previous_layer, &current_layer);
        assert!(!damage.is_empty());
        assert!(
            damage.iter().all(|area| area.area() < bounds().area()),
            "shadow repair must retain bounded partial damage"
        );
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let mut previous = scene(&[original], bounds());
            let mut actual = full(&mut previous, scale);
            let mut next = scene(&current_quads, bounds());
            draw(&mut next, &mut actual, scale, &damage);
            let expected = full(&mut next, scale);
            assert_eq!(
                actual, expected,
                "moving/removing a shadow left stale pixels at DPR{scale}"
            );
        }
    }
}

#[test]
fn shadow_damage_single_paint_keeps_original_alpha_and_color() {
    let mut quad = quad();
    quad.bounds = Rectangle::new(Point::new(24.0, 20.0), Size::new(24.0, 20.0));
    quad.shadow.offset = Vector::new(-10.0, 0.0);
    quad.shadow.blur_radius = 8.0;
    let mut pixels = empty_pixels(1.0);
    let mut mask = tiny_skia::Mask::new(WIDTH as u32, HEIGHT as u32).unwrap();
    adjust_clip_mask(&mut mask, bounds());
    Engine::new().draw_quad(
        &quad,
        &Background::Color(Color::TRANSPARENT),
        Transformation::IDENTITY,
        &mut tiny_skia::PixmapMut::from_bytes(
            &mut pixels,
            WIDTH as u32,
            HEIGHT as u32,
        )
        .unwrap(),
        &mut super::ClipMask::new(&mut mask),
        bounds(),
    );
    let at = (30 * WIDTH as usize + 18) * 4;
    // BGRA bytes: shadow0.16 times interior falloff0.5 => alpha20/255.
    assert_eq!(&pixels[at..at + 4], &[20, 9, 6, 20]);
}

#[test]
fn text_mask_reuse_matches_fresh_masks_through_nested_and_unmasked_runs() {
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let width = (WIDTH * scale) as u32;
        let height = (HEIGHT * scale) as u32;
        let outer = Rectangle::new(Point::new(3.25, 2.5), Size::new(54.5, 39.75))
            * scale;
        let local = Rectangle::new(Point::new(12.125, 7.375), Size::new(17.5, 19.25))
            * scale;
        let other = Rectangle::new(Point::new(33.75, 15.125), Size::new(9.5, 13.75))
            * scale;
        let crossing = Rectangle::new(Point::new(-8.0, -8.0), Size::new(90.0, 75.0))
            * scale;
        let inside = |clip: Rectangle| Rectangle::new(
            Point::new(clip.x + 0.5, clip.y + 0.5),
            Size::new(clip.width * 0.25, clip.height * 0.25),
        );
        let mut actual = tiny_skia::Mask::new(width, height).unwrap();
        let mut cached = super::ClipMask::new(&mut actual);
        // Unmasked runs with a different clip must not falsely mark that clip
        // as the current mask. The later clipped run still needs a rebuild.
        let steps = [
            (outer, crossing),
            (outer, crossing),
            (outer, inside(outer)),
            (local, inside(local)),
            (local, crossing),
            (local, crossing),
            (other, inside(other)),
            (other, crossing),
            (outer, crossing),
            (outer, crossing),
            (local, crossing),
            (outer, inside(outer)),
            (outer, crossing),
        ];
        for (index, (clip, physical)) in steps.into_iter().enumerate() {
            let previous_bytes = cached.pixels.data().to_vec();
            let previous_bounds = cached.bounds;
            let returned = cached.for_bounds(clip, physical);
            if physical.is_within(&clip) {
                assert!(returned.is_none(), "DPR{scale} step{index} is unmasked");
                assert_eq!(cached.pixels.data(), previous_bytes, "unmasked run changed mask bytes");
                assert_eq!(cached.bounds, previous_bounds, "unmasked run changed mask ownership");
            } else {
                let returned = returned.expect("crossing text requires a mask");
                let mut fresh = tiny_skia::Mask::new(width, height).unwrap();
                adjust_clip_mask(&mut fresh, clip);
                assert_eq!(returned.data(), fresh.data(), "DPR{scale} step{index}");
                assert_eq!(cached.bounds, Some(clip));
            }
        }
    }
}

#[test]
fn text_mask_reuse_preserves_fractional_edges_and_restores_after_empty_masks() {
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let width = (WIDTH * scale) as u32;
        let height = (HEIGHT * scale) as u32;
        let outer = bounds() * scale;
        let crossing = Rectangle::new(Point::new(-30.0, -30.0), Size::new(130.0, 110.0))
            * scale;
        let clips = [
            Rectangle::new(Point::new(-2.625, -3.125), Size::new(18.75, 14.5)),
            Rectangle::new(Point::new(58.125, 42.75), Size::new(10.5, 8.25)),
            Rectangle::new(Point::new(-20.125, -19.75), Size::new(5.5, 4.25)),
            Rectangle::new(Point::new(10.125, 8.375), Size::new(0.5, 0.75)),
            Rectangle::new(Point::new(0.125, 0.375), Size::new(63.5, 47.25)),
        ];
        let mut actual = tiny_skia::Mask::new(width, height).unwrap();
        let mut cached = super::ClipMask::new(&mut actual);
        for clip in clips.into_iter().map(|clip| clip * scale) {
            // Reuse each local mask repeatedly, then force the full outer mask
            // back in. An off-surface clip must not leave stale alpha behind.
            for current in [clip, clip, outer, outer, clip, outer] {
                let mut fresh = tiny_skia::Mask::new(width, height).unwrap();
                adjust_clip_mask(&mut fresh, current);
                let reused = cached.for_bounds(current, crossing)
                    .expect("crossing text requires the complete clip mask");
                assert_eq!(reused.data(), fresh.data(), "DPR{scale} clip={current:?}");
                assert_eq!(cached.bounds, Some(current));
            }
        }
    }
}

#[test]
fn contained_work_never_rasterizes_a_clip_and_first_crossing_ignores_stale_pixels() {
    let mut pixels = tiny_skia::Mask::new(64, 48).unwrap();
    pixels.data_mut().fill(17);
    let mut mask = super::ClipMask::new(&mut pixels);
    let clip = Rectangle::new(Point::new(8.0, 6.0), Size::new(35.25, 30.0));
    let small = Rectangle::new(Point::new(9.0, 7.0), Size::new(4.0, 3.0));
    for region in [clip, bounds(), clip] {
        assert!(mask.for_bounds(region, small).is_none());
        assert_eq!(mask.bounds, None);
        assert!(mask.pixels.data().iter().all(|v| *v == 17));
    }
    let mut expected = tiny_skia::Mask::new(64, 48).unwrap();
    adjust_clip_mask(&mut expected, clip);
    assert_eq!(mask.for_bounds(clip, bounds()).unwrap().data(), expected.data());
}

fn cached_text_scene(
    content: Option<&str>,
    anchor: Point,
    horizontal: crate::core::text::Alignment,
    vertical: crate::core::alignment::Vertical,
    clip: Rectangle,
) -> Renderer {
    use crate::core::text::Renderer as _;
    let mut renderer = Renderer::new(Font::MONOSPACE, Pixels(16.0));
    renderer.reset(bounds());
    renderer.with_layer(clip, |renderer| {
        // Keep the layer alive after removing its text. Otherwise whole-layer
        // removal could hide an incorrect individual text damage rectangle.
        renderer.fill_quad(
            Quad { bounds: clip, ..Quad::default() },
            Background::Color(Color::TRANSPARENT),
        );
        if let Some(content) = content {
            renderer.fill_text(
                crate::core::Text {
                    content: content.to_owned(),
                    bounds: Size::new(24.0, 18.0),
                    size: Pixels(16.0),
                    line_height: crate::core::text::LineHeight::Absolute(Pixels(18.0)),
                    font: Font::MONOSPACE,
                    align_x: horizontal,
                    align_y: vertical,
                    shaping: crate::core::text::Shaping::Advanced,
                    wrapping: crate::core::text::Wrapping::None,
                },
                anchor,
                Color::from_rgba(0.95, 0.7, 0.25, 0.85),
                clip,
            );
        }
    });
    renderer
}

#[test]
fn centered_cached_text_change_and_removal_repaint_every_old_glyph_pixel() {
    use crate::core::alignment::Vertical;
    use crate::core::text::Alignment;
    let placements = [
        (Alignment::Center, Vertical::Top, Point::new(24.5, 13.25), bounds()),
        (Alignment::Left, Vertical::Center, Point::new(24.25, 19.5), bounds()),
        (Alignment::Center, Vertical::Center, Point::new(24.5, 19.5), bounds()),
        (
            Alignment::Center,
            Vertical::Center,
            Point::new(8.5, 9.25),
            Rectangle::new(Point::new(5.25, 4.75), Size::new(34.5, 28.5)),
        ),
        (
            Alignment::Center,
            Vertical::Center,
            Point::new(45.5, 34.5),
            Rectangle::new(Point::new(24.5, 20.25), Size::new(24.5, 20.5)),
        ),
    ];
    let mut failures = Vec::new();
    for scale in [1.0, 1.5, 2.0] {
        for (horizontal, vertical, anchor, clip) in placements {
            for (original, replacement) in [("▀", "A"), ("█", "i"), ("W", ".")] {
                for next_content in [Some(replacement), None] {
                    let mut previous = cached_text_scene(Some(original), anchor, horizontal, vertical, clip);
                    let mut actual = full(&mut previous, scale);
                    let blank = full(&mut cached_text_scene(None, anchor, horizontal, vertical, clip), scale);
                    assert_ne!(actual, blank, "fixture glyph {original:?} must paint real pixels at DPR{scale}");
                    let previous_layer = previous.layers().last().expect("persistent text layer").clone();
                    let mut next = cached_text_scene(next_content, anchor, horizontal, vertical, clip);
                    let next_layer = next.layers().last().expect("persistent layer survives text removal").clone();
                    let damage = Layer::damage(&previous_layer, &next_layer);
                    assert!(!damage.is_empty(), "text mutation must invalidate pixels");
                    draw(&mut next, &mut actual, scale, &damage);
                    let expected = full(&mut next, scale);
                    if let Some(first) = actual.iter().zip(&expected).position(|(a, b)| a != b) {
                        let mismatches = actual.iter().zip(&expected).filter(|(a, b)| a != b).count();
                        let pixel = first / 4;
                        let width = (WIDTH * scale) as usize;
                        failures.push(format!("DPR{scale} {horizontal:?}/{vertical:?} anchor={anchor:?} clip={clip:?} old={original:?} next={next_content:?}: {mismatches} differing bytes, first pixel=({}, {})", pixel % width, pixel / width));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "partial text repaint differs from full repaint:\n{}", failures.join("\n"));
}
