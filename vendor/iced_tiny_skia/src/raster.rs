use crate::core::image as raster;
use crate::core::{Rectangle, Size};
use crate::graphics;

use rustc_hash::{FxHashMap, FxHashSet};
use std::cell::RefCell;
use std::collections::hash_map;

#[derive(Debug)]
pub struct Pipeline {
    cache: RefCell<Cache>,
    #[cfg(test)]
    copies: usize,
}

impl Pipeline {
    pub fn new() -> Self {
        Self {
            cache: RefCell::new(Cache::default()),
            #[cfg(test)]
            copies: 0,
        }
    }

    pub fn load(&self, handle: &raster::Handle) -> Result<raster::Allocation, raster::Error> {
        let mut cache = self.cache.borrow_mut();
        let (image, _) = cache.allocate(handle)?;

        #[allow(unsafe_code)]
        Ok(unsafe { raster::allocate(handle, Size::new(image.width(), image.height())) })
    }

    pub fn dimensions(&self, handle: &raster::Handle) -> Option<Size<u32>> {
        let mut cache = self.cache.borrow_mut();
        let (image, _) = cache.allocate(handle).ok()?;

        Some(Size::new(image.width(), image.height()))
    }

    pub fn draw(
        &mut self,
        handle: &raster::Handle,
        filter_method: raster::FilterMethod,
        bounds: Rectangle,
        opacity: f32,
        pixels: &mut tiny_skia::PixmapMut<'_>,
        transform: tiny_skia::Transform,
        clip: Option<(&tiny_skia::Mask, Rectangle)>,
    ) {
        let mut cache = self.cache.borrow_mut();

        let Ok((image, opaque)) = cache.allocate(handle) else {
            return;
        };

        let width_scale = bounds.width / image.width() as f32;
        let height_scale = bounds.height / image.height() as f32;

        let transform = transform.pre_scale(width_scale, height_scale);

        let quality = match filter_method {
            raster::FilterMethod::Linear => tiny_skia::FilterQuality::Bilinear,
            raster::FilterMethod::Nearest => tiny_skia::FilterQuality::Nearest,
        };

        let x = (bounds.x / width_scale) as i32;
        let y = (bounds.y / height_scale) as i32;
        if opaque
            && opacity == 1.0
            && transform.is_identity()
            && copy_opaque(image, pixels, x, y, clip)
        {
            #[cfg(test)]
            {
                self.copies += 1;
            }
            return;
        }
        if let Some((mask, damage)) = clip {
            // draw_pixmap samples the entire wallpaper before masking.
            // Restrict the fill even when the damage crosses an image edge.
            // Keep the sampling origin and mask for exact subpixel edges.
            if let Some(rect) = clipped_damage(damage, transform, x, y, image) {
                pixels.fill_rect(
                    rect,
                    &tiny_skia::Paint {
                        shader: tiny_skia::Pattern::new(
                            image,
                            tiny_skia::SpreadMode::Pad,
                            quality,
                            opacity,
                            tiny_skia::Transform::from_translate(x as f32, y as f32),
                        ),
                        anti_alias: false,
                        ..Default::default()
                    },
                    transform,
                    Some(mask),
                );
                return;
            }
        }
        pixels.draw_pixmap(
            x,
            y,
            image,
            &tiny_skia::PixmapPaint {
                quality,
                opacity,
                ..Default::default()
            },
            transform,
            clip.map(|(mask, _)| mask),
        );
    }

    pub fn trim_cache(&mut self) {
        self.cache.borrow_mut().trim();
    }

    /// Keep already decoded background images while a saved patch supplies
    /// their pixels. A later caret blink must not decode the wallpaper again.
    pub(crate) fn keep_background(&mut self, image: &graphics::Image) {
        if let graphics::Image::Raster { image, .. } = image {
            let _ = self.cache.get_mut().hits.insert(image.handle.id());
        }
    }
}

// With a unit transform Tiny Skia samples the translated pattern at integer
// texels for both filters. Fully opaque SourceOver is then a byte copy. Keep
// the same snapped origin and padded fill as the ordinary masked paint.
fn copy_opaque(
    image: tiny_skia::PixmapRef<'_>,
    pixels: &mut tiny_skia::PixmapMut<'_>,
    x: i32,
    y: i32,
    clip: Option<(&tiny_skia::Mask, Rectangle)>,
) -> bool {
    // Leave tiling, off-surface rounding and clipping at negative origins
    // to tiny-skia 0.11's painter.
    if pixels.width() >= 8192
        || pixels.height() >= 8192
        || x < 0
        || y < 0
        || image.width() > pixels.width().saturating_sub(x as u32)
        || image.height() > pixels.height().saturating_sub(y as u32)
    {
        return false;
    }
    let (mut left, mut top) = (x as usize, y as usize);
    let (mut width, mut height) = (image.width() as usize, image.height() as usize);
    let stride = pixels.width() as usize;
    if let Some((mask, damage)) = clip {
        if mask.width() != pixels.width() || mask.height() != pixels.height() {
            return false;
        }
        if let Some(fill) = clipped_damage(damage, tiny_skia::Transform::identity(), x, y, image) {
            // At unit scale all edges are integer, rounded out by clipped_damage.
            left = fill.left() as usize;
            top = fill.top() as usize;
            width = fill.width() as usize;
            height = fill.height() as usize;
        }
        // Production damage masks contain one hard rectangle. Find its
        // actual scanlines, including rounded edges, before writing anything.
        // A soft pixel or a hole leaves the original painter in charge.
        let scanline = |row: usize| {
            let i = row * stride + left;
            &mask.data()[i..i + width]
        };
        let mut rows = top..top + height;
        let empty = |row: usize| scanline(row).iter().all(|&v| v == 0);
        let Some(first) = rows.find(|&row| !empty(row)) else {
            return true;
        };
        let run = scanline(first);
        let start = run.iter().position(|&v| v != 0).unwrap();
        let end = run.iter().rposition(|&v| v != 0).unwrap() + 1;
        if !run[start..end].iter().all(|&v| v == 255) {
            return false;
        }
        let mut bottom = first + 1;
        for row in rows {
            if scanline(row) == run {
                if row != bottom {
                    return false;
                }
                bottom += 1;
            } else if !empty(row) {
                return false;
            }
        }
        left += start;
        width = end - start;
        top = first;
        height = bottom - first;
    }
    for row in top..top + height {
        let i = row * stride + left;
        let j = (row - y as usize) * image.width() as usize + (left - x as usize);
        pixels.data_mut()[4 * i..4 * (i + width)]
            .copy_from_slice(&image.data()[4 * j..4 * (j + width)]);
    }
    true
}

fn clipped_damage(
    damage: Rectangle,
    transform: tiny_skia::Transform,
    x: i32,
    y: i32,
    image: tiny_skia::PixmapRef<'_>,
) -> Option<tiny_skia::Rect> {
    if transform.kx != 0.0 || transform.ky != 0.0 || transform.sx <= 0.0 || transform.sy <= 0.0 {
        return None;
    }
    // Round outwards in device pixels before undoing the image transform.
    let left = (damage.x.floor() - 1.0 - transform.tx) / transform.sx;
    let top = (damage.y.floor() - 1.0 - transform.ty) / transform.sy;
    let right = ((damage.x + damage.width).ceil() + 1.0 - transform.tx) / transform.sx;
    let bottom = ((damage.y + damage.height).ceil() + 1.0 - transform.ty) / transform.sy;
    // Clamp the padded fill so SpreadMode::Pad never paints outside the image.
    let full = tiny_skia::IntRect::from_xywh(x, y, image.width(), image.height())?.to_rect();
    // At 1x Tiny Skia rounds a negative origin and the width separately.
    // Preserve draw_pixmap's far edge when clipping could change that rounding.
    if transform.is_identity()
        && ((x < 0 && right >= full.right()) || (y < 0 && bottom >= full.bottom()))
    {
        return None;
    }
    let fill = full.intersect(&tiny_skia::Rect::from_ltrb(left, top, right, bottom)?)?;
    (fill != full && fill.width() > 0.0 && fill.height() > 0.0).then_some(fill)
}

#[derive(Debug, Default)]
struct Cache {
    entries: FxHashMap<raster::Id, Option<Entry>>,
    hits: FxHashSet<raster::Id>,
}

impl Cache {
    pub fn allocate(
        &mut self,
        handle: &raster::Handle,
    ) -> Result<(tiny_skia::PixmapRef<'_>, bool), raster::Error> {
        let id = handle.id();

        if let hash_map::Entry::Vacant(entry) = self.entries.entry(id) {
            let image = match graphics::image::load(handle) {
                Ok(image) => image,
                Err(error) => {
                    let _ = entry.insert(None);

                    return Err(error);
                }
            };

            if image.width() == 0 || image.height() == 0 {
                return Err(raster::Error::Empty);
            }

            let (pixels, opaque) = premultiplied_bgra(&image);
            let _ = entry.insert(Some(Entry {
                width: image.width(),
                height: image.height(),
                pixels,
                opaque,
            }));
        }

        let _ = self.hits.insert(id);

        Ok(self
            .entries
            .get(&id)
            .unwrap()
            .as_ref()
            .map(|entry| {
                let image = tiny_skia::PixmapRef::from_bytes(
                    bytemuck::cast_slice(&entry.pixels),
                    entry.width,
                    entry.height,
                )
                .expect("Build pixmap from image bytes");
                (image, entry.opaque)
            })
            .expect("Image should be allocated"))
    }

    fn trim(&mut self) {
        self.entries.retain(|key, _| self.hits.contains(key));
        self.hits.clear();
    }
}

#[derive(Debug)]
struct Entry {
    width: u32,
    height: u32,
    pixels: Vec<u32>,
    opaque: bool,
}

// Iced keeps the source in a shared byte slice, which may include trailing
// bytes. Only convert pixels inside the validated image dimensions. Decoded
// video is opaque and needs just a red/blue swap for the software surface.
fn premultiplied_bgra(image: &graphics::image::Buffer) -> (Vec<u32>, bool) {
    let len = image.width() as usize * image.height() as usize * 4;
    let rgba: &[[u8; 4]] = bytemuck::cast_slice(&image.as_raw()[..len]);
    let mut opaque = true;
    let pixels = rgba
        .iter()
        .map(|&[r, g, b, a]| {
            if a == u8::MAX {
                u32::from_ne_bytes([b, g, r, a])
            } else {
                opaque = false;
                bytemuck::cast(tiny_skia::ColorU8::from_rgba(b, g, r, a).premultiply())
            }
        })
        .collect();
    (pixels, opaque)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallpaper_damage_intersects_the_image_and_rejects_full_or_empty_fills() {
        let image = tiny_skia::Pixmap::new(96, 64).unwrap();
        let fill = |x, y, width, height| {
            clipped_damage(
                Rectangle {
                    x,
                    y,
                    width,
                    height,
                },
                tiny_skia::Transform::identity(),
                4,
                5,
                image.as_ref(),
            )
        };
        assert_eq!(
            fill(1.5, 2.25, 11.5, 6.25),
            tiny_skia::Rect::from_ltrb(4.0, 5.0, 14.0, 10.0)
        );
        assert_eq!(
            fill(92.5, 62.125, 19.875, 17.5),
            tiny_skia::Rect::from_ltrb(91.0, 61.0, 100.0, 69.0)
        );
        assert!(fill(0.0, 0.0, 104.0, 80.0).is_none());
        assert!(fill(101.0, 30.0, 1.0, 9.0).is_none());
    }

    #[test]
    fn wallpaper_damage_preserves_texture_coordinates_and_masked_edges() {
        let bytes: Vec<u8> = (0..96 * 64)
            .flat_map(|i| [i as u8, (i / 12) as u8, 231, (i * 17) as u8])
            .collect();
        let handle = raster::Handle::from_rgba(96, 64, bytes);
        let mut pipeline = Pipeline::new();
        let mut cache = Cache::default();
        let (image, _) = cache.allocate(&handle).unwrap();
        let mut mask = tiny_skia::Mask::new(208, 144).unwrap();
        for (scale, rotation, origin) in [
            (0.75, 0.0, -4.25),
            (1.0, 0.0, -4.25),
            (1.0, 0.0, 4.25),
            (1.25, 0.0, -4.25),
            (1.5, 0.0, -4.25),
            (2.0, 0.0, -4.25),
            (1.0, 15.0, -4.25),
        ] {
            let bounds = Rectangle {
                x: origin,
                y: 2.5,
                width: 96.0 * scale,
                height: 64.0 * scale,
            };
            let transform = tiny_skia::Transform::from_rotate(rotation);
            let mapped = transform.pre_scale(scale, scale);
            let x = (bounds.x / scale) as i32;
            let y = (bounds.y / scale) as i32;
            let right = (x + 96) as f32 * scale;
            let bottom = (y + 64) as f32 * scale;
            for (left, top, clipped) in [
                (0.25, 0.0, true),
                (16.25, 12.0, true),
                (16.25, 12.625, true),
                (right - 7.5, bottom - 6.875, scale != 1.0 || x >= 0),
            ] {
                let damage = Rectangle {
                    x: left,
                    y: top,
                    width: 19.875,
                    height: 17.5,
                };
                assert_eq!(
                    clipped_damage(damage, mapped, x, y, image).is_some(),
                    clipped && rotation == 0.0
                );
                crate::engine::adjust_clip_mask(&mut mask, damage);
                for (method, quality) in [
                    (
                        raster::FilterMethod::Nearest,
                        tiny_skia::FilterQuality::Nearest,
                    ),
                    (
                        raster::FilterMethod::Linear,
                        tiny_skia::FilterQuality::Bilinear,
                    ),
                ] {
                    let mut expected = tiny_skia::Pixmap::new(mask.width(), mask.height()).unwrap();
                    expected.fill(tiny_skia::Color::from_rgba8(47, 89, 157, 183));
                    let mut actual = expected.clone();
                    expected.draw_pixmap(
                        x,
                        y,
                        image,
                        &tiny_skia::PixmapPaint {
                            quality,
                            opacity: 0.65,
                            ..Default::default()
                        },
                        mapped,
                        Some(&mask),
                    );
                    pipeline.draw(
                        &handle,
                        method,
                        bounds,
                        0.65,
                        &mut actual.as_mut(),
                        transform,
                        Some((&mask, damage)),
                    );
                    assert!(
                        actual.data() == expected.data(),
                        "scale={scale} rotation={rotation} damage={damage:?} filter={method:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn opaque_copy_matches_source_over_with_both_filters_and_real_masks() {
        let bytes: Vec<_> = (0..37 * 23)
            .flat_map(|i| [i as u8, (i >> 3) as u8, (i * 27) as u8, 255])
            .collect();
        let handle = raster::Handle::from_rgba(37, 23, bytes);
        let mut pipeline = Pipeline::new();
        let mut cache = Cache::default();
        let (image, opaque) = cache.allocate(&handle).unwrap();
        assert!(opaque);
        let mut mask = tiny_skia::Mask::new(53, 39).unwrap();
        let damage = Rectangle {
            x: 11.25,
            y: 10.75,
            width: 21.5,
            height: 13.875,
        };
        for (method, quality) in [
            (
                raster::FilterMethod::Linear,
                tiny_skia::FilterQuality::Bilinear,
            ),
            (
                raster::FilterMethod::Nearest,
                tiny_skia::FilterQuality::Nearest,
            ),
        ] {
            for (origin, coverage, fast) in [
                (0.0, None, true),
                (4.75, Some(255), true),
                (4.75, Some(0), false),
                (4.75, Some(127), false),
                (16.0, None, true),
                (17.0, None, false),
                (-1.0, None, false),
            ] {
                crate::engine::adjust_clip_mask(&mut mask, damage);
                if let Some(value) = coverage {
                    mask.data_mut()[22 * 53 + 23] = value;
                }
                let clip = coverage.map(|_| (&mask, damage));
                let mut expected = tiny_skia::Pixmap::new(53, 39).unwrap();
                expected.fill(tiny_skia::Color::from_rgba8(31, 170, 57, 114));
                let mut actual = expected.clone();
                let transform = tiny_skia::Transform::identity();
                expected.draw_pixmap(
                    origin as i32,
                    6,
                    image,
                    &tiny_skia::PixmapPaint {
                        quality,
                        ..Default::default()
                    },
                    transform,
                    clip.map(|(m, _)| m),
                );
                let before = pipeline.copies;
                pipeline.draw(
                    &handle,
                    method,
                    Rectangle {
                        x: origin,
                        y: 6.875,
                        width: 37.,
                        height: 23.,
                    },
                    1.,
                    &mut actual.as_mut(),
                    transform,
                    clip,
                );
                assert_eq!(pipeline.copies - before, usize::from(fast));
                assert!(
                    actual.data() == expected.data(),
                    "origin={origin} mask={coverage:?} filter={method:?}"
                );
            }
        }
    }

    #[test]
    fn opaque_copy_falls_back_for_one_translucent_texel_opacity_scale_rotation_and_tiling() {
        let mut pipeline = Pipeline::new();
        for (alpha, opacity, scale, angle, width) in [
            (254, 1., 1., 0., 64),
            (255, 0.99, 1., 0., 64),
            (255, 1., 1.25, 0., 64),
            (255, 1., 1., 5., 64),
            (255, 1., 1., 0., 8192),
        ] {
            let mut bytes = [231u8, 62, 190, 255].repeat(19 * 11);
            *bytes.last_mut().unwrap() = alpha;
            let handle = raster::Handle::from_rgba(19, 11, bytes);
            let mut cache = Cache::default();
            let (image, opaque) = cache.allocate(&handle).unwrap();
            assert_eq!(opaque, alpha == 255);
            let mut expected = tiny_skia::Pixmap::new(width, 34).unwrap();
            expected.fill(tiny_skia::Color::from_rgba8(27, 56, 171, 143));
            let mut actual = expected.clone();
            let transform = tiny_skia::Transform::from_rotate(angle);
            expected.draw_pixmap(
                4,
                4,
                image,
                &tiny_skia::PixmapPaint {
                    quality: tiny_skia::FilterQuality::Bilinear,
                    opacity,
                    ..Default::default()
                },
                transform.pre_scale(scale, scale),
                None,
            );
            pipeline.draw(
                &handle,
                raster::FilterMethod::Linear,
                Rectangle {
                    x: 4. * scale,
                    y: 4. * scale,
                    width: 19. * scale,
                    height: 11. * scale,
                },
                opacity,
                &mut actual.as_mut(),
                transform,
                None,
            );
            assert_eq!(pipeline.copies, 0);
            assert!(actual.data() == expected.data());
        }
    }

    #[test]
    fn software_pixels_preserve_every_alpha_and_ignore_trailing_bytes() {
        let mut bytes = Vec::new();
        let mut expected = Vec::new();
        for a in 0..=u8::MAX {
            let [r, g, b] = [0x7d, a ^ 0x41, 0x15];
            bytes.extend_from_slice(&[r, g, b, a]);
            expected.push(bytemuck::cast::<_, u32>(
                tiny_skia::ColorU8::from_rgba(b, g, r, a).premultiply(),
            ));
        }
        bytes.extend_from_slice(&[0xff; 7]);
        let image = graphics::image::Buffer::from_raw(16, 16, bytes.into()).unwrap();
        assert_eq!(premultiplied_bgra(&image), (expected, false));
    }
}
