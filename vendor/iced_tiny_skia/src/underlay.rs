//! Reuse the background behind a fixed-size animation. A surface owns at
//! most one small patch. All primitives from the changing image onwards are
//! still composited normally, including transparency and text overlays.
use crate::Layer;
use crate::core::{Rectangle, Size};
use crate::graphics::{Image, Viewport};

// Tiny Skia truncates the pattern origin in source pixels. Enlarging a
// small raster can move the actual paint outside its one-pixel damage
// fringe, where restoring a rectangle would undo untouched edge pixels.
fn inside_damage(image: &Image, damage: Rectangle) -> bool {
    let Image::Raster { image, bounds, .. } = image else {
        return false;
    };
    let crate::core::image::Handle::Rgba { width, height, .. } = &image.handle
    else {
        return false;
    };
    if f32::from(image.rotation) != 0.0 || *width == 0 || *height == 0 {
        return false;
    }
    let sx = bounds.width / *width as f32;
    let sy = bounds.height / *height as f32;
    Rectangle {
        x: (bounds.x / sx).trunc() * sx,
        y: (bounds.y / sy).trunc() * sy,
        ..*bounds
    }
    .is_within(&damage)
}

#[derive(Debug, PartialEq)]
struct Key {
    layer: usize,
    image: usize,
    bounds: Rectangle,
    size: Size<u32>,
    scale: f32,
}

impl Key {
    fn replacement(
        previous: &[Layer],
        current: &[Layer],
        damage: &[Rectangle],
        viewport: &Viewport,
    ) -> Option<Self> {
        // Layer::damage emits both expanded image bounds for a replacement.
        // Account for *all* the raw damage before grouping, so any other
        // changed primitive invalidates the saved background.
        let [before, after] = damage else {
            return None;
        };
        if before != after || previous.len() != current.len() {
            return None;
        }
        for (layer, (old, new)) in previous.iter().zip(current).enumerate() {
            if old.bounds != new.bounds || old.images.len() != new.images.len()
            {
                return None;
            }
            for (image, (a, b)) in
                old.images.iter().zip(&new.images).enumerate()
            {
                if a == b {
                    continue;
                }
                if !inside_damage(a, *before)
                    || !inside_damage(b, *after)
                    || a.bounds() != b.bounds()
                    || b.bounds().expand(1.0) != *after
                    || !after.is_within(&new.bounds)
                    || !after.is_within(&Rectangle::with_size(
                        viewport.logical_size(),
                    ))
                {
                    return None;
                }
                return Some(Self {
                    layer,
                    image,
                    // Use the same floating point intersection as damage::group.
                    bounds: after.intersection(&Rectangle::with_size(
                        viewport.logical_size(),
                    ))?,
                    size: viewport.physical_size(),
                    scale: viewport.scale_factor(),
                });
            }
        }
        None
    }

    fn rows(&self) -> impl Iterator<Item = std::ops::Range<usize>> {
        let bounds = self.bounds * self.scale;
        let stride = self.size.width as usize * 4;
        let left = (bounds.x.floor() as usize * 4).min(stride);
        let right = ((bounds.x + bounds.width).ceil() as usize * 4).min(stride);
        let bottom =
            ((bounds.y + bounds.height).ceil() as u32).min(self.size.height);
        (bounds.y.floor() as u32..bottom).map(move |y| {
            let offset = y as usize * stride;
            offset + left..offset + right
        })
    }
}

#[derive(Debug)]
pub(crate) struct Underlay {
    key: Key,
    bytes: Vec<u8>,
}

impl Underlay {
    pub(crate) fn prepare(
        cached: Option<Self>,
        previous: &[Layer],
        current: &[Layer],
        damage: &[Rectangle],
        viewport: &Viewport,
    ) -> Option<Self> {
        let key = Key::replacement(previous, current, damage, viewport)?;
        if let Some(saved) = cached.filter(|saved| saved.key == key) {
            return Some(saved);
        }
        let mut rows = key.rows();
        let first = rows.next()?;
        let size = first.len().checked_mul(rows.count() + 1)?;
        if size == 0 || size > 4 * 1024 * 1024 {
            return None;
        }
        Some(Self {
            key,
            bytes: Vec::with_capacity(size),
        })
    }

    pub(crate) fn restore(
        &self,
        pixels: &mut tiny_skia::PixmapMut<'_>,
    ) -> Option<(usize, usize)> {
        if self.bytes.is_empty() {
            return None;
        }
        let mut src = self.bytes.as_slice();
        for row in self.key.rows() {
            pixels.data_mut()[row.clone()].copy_from_slice(&src[..row.len()]);
            src = &src[row.len()..];
        }
        Some((self.key.layer, self.key.image))
    }

    pub(crate) fn capture(
        &mut self,
        layer: usize,
        image: usize,
        pixels: &mut tiny_skia::PixmapMut<'_>,
    ) {
        if !self.bytes.is_empty()
            || layer != self.key.layer
            || image != self.key.image
        {
            return;
        }
        for row in self.key.rows() {
            self.bytes.extend_from_slice(&pixels.data_mut()[row]);
        }
    }
}

#[cfg(all(test, feature = "image"))]
mod tests {
    use super::*;
    use crate::Renderer;
    use crate::core::image::{Handle, Renderer as _};
    use crate::core::renderer::Quad;
    use crate::core::{Background, Color, Font, Pixels, Point, Renderer as _};
    use crate::graphics::damage;

    fn frame(
        value: u8,
        origin: f32,
        width: f32,
        background: Color,
    ) -> Renderer {
        let mut renderer = Renderer::new(Font::MONOSPACE, Pixels(12.0));
        let area = Rectangle::with_size(Size::new(4096.0, 4096.0));
        renderer.reset(area);
        renderer.fill_quad(
            Quad {
                bounds: area,
                ..Quad::default()
            },
            Background::Color(background),
        );
        let handle =
            Handle::from_rgba(32, 24, [value, 241, 22, value].repeat(32 * 24));
        let rect = Rectangle::new(
            Point::new(origin, 8.125),
            Size::new(width, width / 2.0),
        );
        renderer.draw_image(crate::core::Image::new(handle), rect, area);
        renderer.with_layer(rect, |renderer| {
            renderer.fill_quad(
                Quad {
                    bounds: Rectangle::new(
                        Point::new(17.0, 11.0),
                        Size::new(4.0, 5.0),
                    ),
                    shadow: crate::core::Shadow {
                        color: Color::from_rgba8(0, 35, 132, 0.6),
                        offset: crate::core::Vector::new(1.0, 1.0),
                        blur_radius: 2.0,
                    },
                    ..Quad::default()
                },
                Background::Color(Color::from_rgba8(123, 21, 32, 0.55)),
            );
        });
        renderer
    }

    fn diff(old: &[Layer], new: &[Layer]) -> Vec<Rectangle> {
        damage::diff(old, new, |layer| vec![layer.bounds], Layer::damage)
    }

    #[test]
    fn shadow_damage_matches_uncached_alpha_and_fractional_scale() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let viewport =
                Viewport::with_physical_size(Size::new(96, 80), scale);
            let mut pixels = tiny_skia::Pixmap::new(96, 80).unwrap();
            let mut mask = tiny_skia::Mask::new(96, 80).unwrap();
            let mut expected = pixels.clone();
            let mut saved = None;
            let mut previous = Vec::new();
            for value in [10, 255, 32, 0, 166] {
                let mut renderer = frame(value, 13.75, 24.25, Color::WHITE);
                let current = renderer.layers().to_vec();
                let raw = diff(&previous, &current);
                saved = Underlay::prepare(
                    saved, &previous, &current, &raw, &viewport,
                );
                assert_eq!(saved.is_some(), value != 10);
                assert_eq!(
                    saved.as_ref().is_some_and(|s| !s.bytes.is_empty()),
                    !matches!(value, 10 | 255)
                );
                let regions = damage::group(
                    raw,
                    Rectangle::with_size(viewport.logical_size()),
                );
                renderer.draw(
                    &mut expected.as_mut(),
                    &mut mask,
                    &viewport,
                    &regions,
                    Color::BLACK,
                );
                renderer.draw_with_underlay(
                    &mut pixels.as_mut(),
                    &mut mask,
                    &viewport,
                    &regions,
                    Color::BLACK,
                    saved.as_mut(),
                );
                assert!(
                    pixels.data() == expected.data(),
                    "scale={scale}, alpha={value}"
                );
                previous = current;
            }
        }
    }

    #[test]
    fn shadow_damage_preserves_the_mask_edge_on_enlarged_rasters() {
        let handle = Handle::from_rgba(8, 6, [100, 200, 44, 128].repeat(48));
        let bounds =
            Rectangle::new(Point::new(13.75, 8.125), Size::new(24.25, 12.125));
        let raster = Image::Raster {
            image: crate::core::Image::new(handle),
            bounds,
            clip_bounds: bounds,
        };
        // The actual left edge truncates to x=12.125. The mask starts
        // at x=12.75, leaving column 12 outside its cleared background.
        assert!(!inside_damage(&raster, bounds.expand(1.0)));
    }

    #[test]
    fn shadow_damage_rejects_other_changes_clipping_and_large_patches() {
        let clean = frame(0, 5.0, 24.0, Color::WHITE).layers().to_vec();
        for (old, mut new, scale) in [
            (clean.clone(), frame(1, 5.0, 24.0, Color::BLACK), 1.0),
            (clean.clone(), frame(2, 8.0, 24.0, Color::WHITE), 1.0),
            (
                frame(0, 0.0, 24.0, Color::WHITE).layers().to_vec(),
                frame(3, 0.0, 24.0, Color::WHITE),
                1.0,
            ),
            // Exercise the physical byte cap with a small logical frame.
            (clean, frame(4, 5.0, 24.0, Color::WHITE), 64.0),
        ] {
            let current = new.layers();
            let raw = diff(&old, current);
            let view =
                Viewport::with_physical_size(Size::new(4096, 4096), scale);
            assert!(
                Underlay::prepare(None, &old, current, &raw, &view).is_none()
            );
        }
    }
}
