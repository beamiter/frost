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
            // draw_pixmap samples the entire wallpaper before masking. When
            // damage lies inside it, restrict the fill, not the texture or
            // its sampling origin. Retain the mask for exact subpixel edges.
            if let Some(rect) = interior_damage(damage, transform, x, y, image) {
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
}

fn interior_damage(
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
    if left < x as f32
        || top < y as f32
        || right > x as f32 + image.width() as f32
        || bottom > y as f32 + image.height() as f32
    {
        return None;
    }
    tiny_skia::Rect::from_ltrb(left, top, right, bottom)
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
    fn wallpaper_damage_preserves_texture_coordinates_and_masked_edges() {
        let bytes: Vec<u8> = (0..96 * 64)
            .flat_map(|i| [i as u8, (i / 12) as u8, 231, (i * 17) as u8])
            .collect();
        let handle = raster::Handle::from_rgba(96, 64, bytes);
        let mut pipeline = Pipeline::new();
        let mut cache = Cache::default();
        let image = cache.allocate(&handle).unwrap();
        let mut mask = tiny_skia::Mask::new(104, 80).unwrap();
        for (scale, rotation) in [(0.75, 0.0), (1.0, 0.0), (1.25, 0.0), (1.0, 15.0)] {
            let bounds = Rectangle {
                x: -4.25,
                y: 2.5,
                width: 96.0 * scale,
                height: 64.0 * scale,
            };
            let transform = tiny_skia::Transform::from_rotate(rotation);
            let mapped = transform.pre_scale(scale, scale);
            let x = (bounds.x / scale) as i32;
            let y = (bounds.y / scale) as i32;
            for top in [0.0, 12.0, 12.625] {
                let damage = Rectangle {
                    x: 16.25,
                    y: top,
                    width: 19.875,
                    height: 17.5,
                };
                assert_eq!(
                    interior_damage(damage, mapped, x, y, image).is_some(),
                    top > 0.0 && rotation == 0.0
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
                    let mut expected = tiny_skia::Pixmap::new(104, 80).unwrap();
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
                        "scale={scale} rotation={rotation} top={top} filter={method:?}"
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
