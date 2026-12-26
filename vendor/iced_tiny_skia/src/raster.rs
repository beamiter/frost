use crate::core::image as raster;
use crate::core::{Rectangle, Size};
use crate::graphics;

use rustc_hash::{FxHashMap, FxHashSet};
use std::cell::RefCell;
use std::collections::hash_map;

#[derive(Debug)]
pub struct Pipeline {
    cache: RefCell<Cache>,
}

impl Pipeline {
    pub fn new() -> Self {
        Self {
            cache: RefCell::new(Cache::default()),
        }
    }

    pub fn load(
        &self,
        handle: &raster::Handle,
    ) -> Result<raster::Allocation, raster::Error> {
        let mut cache = self.cache.borrow_mut();
        let image = cache.allocate(handle)?;

        #[allow(unsafe_code)]
        Ok(unsafe {
            raster::allocate(handle, Size::new(image.width(), image.height()))
        })
    }

    pub fn dimensions(&self, handle: &raster::Handle) -> Option<Size<u32>> {
        let mut cache = self.cache.borrow_mut();
        let image = cache.allocate(handle).ok()?;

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

        let Ok(image) = cache.allocate(handle) else {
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
    ) -> Result<tiny_skia::PixmapRef<'_>, raster::Error> {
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

            let _ = entry.insert(Some(Entry {
                width: image.width(),
                height: image.height(),
                pixels: premultiplied_bgra(&image),
            }));
        }

        let _ = self.hits.insert(id);

        Ok(self
            .entries
            .get(&id)
            .unwrap()
            .as_ref()
            .map(|entry| {
                tiny_skia::PixmapRef::from_bytes(
                    bytemuck::cast_slice(&entry.pixels),
                    entry.width,
                    entry.height,
                )
                .expect("Build pixmap from image bytes")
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
}

// Iced keeps the source in a shared byte slice, which may include trailing
// bytes. Only convert pixels inside the validated image dimensions. Decoded
// video is opaque and needs just a red/blue swap for the software surface.
fn premultiplied_bgra(image: &graphics::image::Buffer) -> Vec<u32> {
    let len = image.width() as usize * image.height() as usize * 4;
    let rgba: &[[u8; 4]] = bytemuck::cast_slice(&image.as_raw()[..len]);
    rgba.iter()
        .map(|&[r, g, b, a]| {
            if a == u8::MAX {
                u32::from_ne_bytes([b, g, r, a])
            } else {
                bytemuck::cast(tiny_skia::ColorU8::from_rgba(b, g, r, a).premultiply())
            }
        })
        .collect()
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
        let image = cache.allocate(&handle).unwrap();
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
        assert_eq!(premultiplied_bgra(&image), expected);
    }
}
