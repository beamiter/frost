mod glyph_blit;

use crate::engine::ClipMask;
use crate::core::alignment;
use crate::core::text::{Alignment, Shaping};
use crate::core::{Color, Font, Pixels, Point, Rectangle, Transformation};
use crate::graphics::text::cache::{self, Cache};
use crate::graphics::text::editor;
use crate::graphics::text::font_system;
use crate::graphics::text::paragraph;

use rustc_hash::{FxHashMap, FxHashSet};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{VecDeque, hash_map};

#[derive(Debug)]
pub struct Pipeline {
    glyph_cache: GlyphCache,
    cache: RefCell<Cache>,
}

impl Pipeline {
    pub fn new() -> Self {
        Pipeline {
            glyph_cache: GlyphCache::new(),
            cache: RefCell::new(Cache::new()),
        }
    }

    // TODO: Shared engine
    #[allow(dead_code)]
    pub fn load_font(&mut self, bytes: Cow<'static, [u8]>) {
        font_system()
            .write()
            .expect("Write font system")
            .load_font(bytes);

        self.cache = RefCell::new(Cache::new());
    }

    pub fn draw_paragraph(
        &mut self,
        paragraph: &paragraph::Weak,
        position: Point,
        color: Color,
        pixels: &mut tiny_skia::PixmapMut<'_>,
        clip_mask: &mut ClipMask<'_>,
        clip: Rectangle,
        transformation: Transformation,
    ) {
        let Some(paragraph) = paragraph.upgrade() else {
            return;
        };

        let mut font_system = font_system().write().expect("Write font system");

        draw(
            font_system.raw(),
            &mut self.glyph_cache,
            paragraph.buffer(),
            position,
            color,
            pixels,
            clip_mask,
            clip,
            transformation,
        );
    }

    pub fn draw_editor(
        &mut self,
        editor: &editor::Weak,
        position: Point,
        color: Color,
        pixels: &mut tiny_skia::PixmapMut<'_>,
        clip_mask: &mut ClipMask<'_>,
        clip: Rectangle,
        transformation: Transformation,
    ) {
        let Some(editor) = editor.upgrade() else {
            return;
        };

        let mut font_system = font_system().write().expect("Write font system");

        draw(
            font_system.raw(),
            &mut self.glyph_cache,
            editor.buffer(),
            position,
            color,
            pixels,
            clip_mask,
            clip,
            transformation,
        );
    }

    pub fn draw_cached(
        &mut self,
        content: &str,
        bounds: Rectangle,
        color: Color,
        size: Pixels,
        line_height: Pixels,
        font: Font,
        align_x: Alignment,
        align_y: alignment::Vertical,
        shaping: Shaping,
        pixels: &mut tiny_skia::PixmapMut<'_>,
        clip_mask: &mut ClipMask<'_>,
        clip: Rectangle,
        transformation: Transformation,
    ) {
        let line_height = f32::from(line_height);

        let mut font_system = font_system().write().expect("Write font system");
        let font_system = font_system.raw();

        let key = cache::Key {
            bounds: bounds.size(),
            content,
            font,
            size: size.into(),
            line_height,
            shaping,
            align_x,
        };

        let (_, entry) = self.cache.get_mut().allocate(font_system, key);

        let width = entry.min_bounds.width;
        let height = entry.min_bounds.height;

        let x = match align_x {
            Alignment::Default | Alignment::Left | Alignment::Justified => {
                bounds.x
            }
            Alignment::Center => bounds.x - width / 2.0,
            Alignment::Right => bounds.x - width,
        };

        let y = match align_y {
            alignment::Vertical::Top => bounds.y,
            alignment::Vertical::Center => bounds.y - height / 2.0,
            alignment::Vertical::Bottom => bounds.y - height,
        };

        draw(
            font_system,
            &mut self.glyph_cache,
            &entry.buffer,
            Point::new(x, y),
            color,
            pixels,
            clip_mask,
            clip,
            transformation,
        );
    }

    pub fn draw_raw(
        &mut self,
        buffer: &cosmic_text::Buffer,
        position: Point,
        color: Color,
        pixels: &mut tiny_skia::PixmapMut<'_>,
        clip_mask: &mut ClipMask<'_>,
        clip: Rectangle,
        transformation: Transformation,
    ) {
        let mut font_system = font_system().write().expect("Write font system");

        draw(
            font_system.raw(),
            &mut self.glyph_cache,
            buffer,
            position,
            color,
            pixels,
            clip_mask,
            clip,
            transformation,
        );
    }

    pub fn trim_cache(&mut self) {
        self.cache.get_mut().trim();
        self.glyph_cache.trim();
    }
}

fn draw(
    font_system: &mut cosmic_text::FontSystem,
    glyph_cache: &mut GlyphCache,
    buffer: &cosmic_text::Buffer,
    position: Point,
    color: Color,
    pixels: &mut tiny_skia::PixmapMut<'_>,
    clip_mask: &mut ClipMask<'_>,
    clip: Rectangle,
    transformation: Transformation,
) {
    let position = position * transformation;

    for run in buffer.layout_runs() {
        for glyph in run.glyphs {
            let physical_glyph = glyph.physical(
                (position.x, position.y),
                transformation.scale_factor(),
            );

            if let Some((buffer, placement)) = glyph_cache.allocate(
                physical_glyph.cache_key,
                glyph.color_opt.map(from_color).unwrap_or(color),
                font_system,
            ) {
                let pixmap = tiny_skia::PixmapRef::from_bytes(
                    buffer,
                    placement.width,
                    placement.height,
                )
                .expect("Create glyph pixel map");

                let opacity = color.a
                    * glyph
                        .color_opt
                        .map(|c| c.a() as f32 / 255.0)
                        .unwrap_or(1.0);

                // A text layout's anchor and its clip do not describe the
                // actual glyph ink. Test the final raster rectangle so that
                // clipped edge rows cannot paint into a neighbouring layer.
                let x = physical_glyph.x + placement.left;
                let y = physical_glyph.y - placement.top
                    + (run.line_y * transformation.scale_factor()).round() as i32;
                let ink = Rectangle {
                    x: x as f32,
                    y: y as f32,
                    width: placement.width as f32,
                    height: placement.height as f32,
                };
                if !clip.intersects(&ink) {
                    continue;
                }

                if opacity == 1.0 && ink.is_within(&clip)
                    && glyph_blit::blit(pixels, pixmap, x, y)
                {
                    continue;
                }
                pixels.draw_pixmap(
                    x,
                    y,
                    pixmap,
                    &tiny_skia::PixmapPaint {
                        opacity,
                        ..tiny_skia::PixmapPaint::default()
                    },
                    tiny_skia::Transform::identity(),
                    clip_mask.for_bounds(clip, ink),
                );
            }
        }
    }
}

fn from_color(color: cosmic_text::Color) -> Color {
    let [r, g, b, a] = color.as_rgba();

    Color::from_rgba8(r, g, b, a as f32 / 255.0)
}

/// Keep the color-independent Swash raster for changing ANSI foregrounds.
/// Unlike a second generation-wide trim, a FIFO evicts at most one glyph
/// per miss. Large images are rendered normally without retaining a copy.
#[derive(Debug, Default)]
struct Rasters {
    swash: Option<cosmic_text::SwashCache>,
    order: VecDeque<cosmic_text::CacheKey>,
}

impl Rasters {
    const LIMIT: usize = 512;
    const MAX_BYTES: usize = 4096;

    fn get(
        &mut self,
        key: cosmic_text::CacheKey,
        render: impl FnOnce(&mut cosmic_text::SwashCache) -> Option<cosmic_text::SwashImage>,
    ) -> Option<Cow<'_, cosmic_text::SwashImage>> {
        let swash = self.swash.get_or_insert_with(cosmic_text::SwashCache::new);
        if !swash.image_cache.contains_key(&key) {
            let image = render(swash)?;
            if image.data.capacity() > Self::MAX_BYTES {
                return Some(Cow::Owned(image));
            }
            if self.order.len() == Self::LIMIT {
                let oldest = self.order.pop_front().expect("full raster cache");
                let _ = swash.image_cache.remove(&oldest);
            }
            self.order.push_back(key);
            let _ = swash.image_cache.insert(key, Some(image));
        }
        swash.image_cache[&key].as_ref().map(Cow::Borrowed)
    }
}

#[derive(Debug, Default)]
struct GlyphCache {
    rasters: Rasters,
    entries: FxHashMap<
        (cosmic_text::CacheKey, [u8; 3]),
        (Vec<u32>, cosmic_text::Placement),
    >,
    recently_used: FxHashSet<(cosmic_text::CacheKey, [u8; 3])>,
    trim_count: usize,
}

impl GlyphCache {
    const TRIM_INTERVAL: usize = 300;
    const CAPACITY_LIMIT: usize = 16 * 1024;

    fn new() -> Self {
        GlyphCache::default()
    }

    fn allocate(
        &mut self,
        cache_key: cosmic_text::CacheKey,
        color: Color,
        font_system: &mut cosmic_text::FontSystem,
    ) -> Option<(&[u8], cosmic_text::Placement)> {
        let [r, g, b, _a] = color.into_rgba8();
        let key = (cache_key, [r, g, b]);

        if let hash_map::Entry::Vacant(entry) = self.entries.entry(key) {
            // TODO: Outline support
            let image = self.rasters.get(cache_key, |swash| {
                swash.get_image_uncached(font_system, cache_key)
            })?;

            let glyph_size = image.placement.width as usize
                * image.placement.height as usize;

            if glyph_size == 0 {
                return None;
            }

            let mut buffer = vec![0u32; glyph_size];

            match image.content {
                cosmic_text::SwashContent::Mask => {
                    let mut i = 0;

                    // TODO: Blend alpha

                    for _y in 0..image.placement.height {
                        for _x in 0..image.placement.width {
                            buffer[i] = bytemuck::cast(
                                tiny_skia::ColorU8::from_rgba(
                                    b,
                                    g,
                                    r,
                                    image.data[i],
                                )
                                .premultiply(),
                            );

                            i += 1;
                        }
                    }
                }
                cosmic_text::SwashContent::Color => {
                    let mut i = 0;

                    for _y in 0..image.placement.height {
                        for _x in 0..image.placement.width {
                            // TODO: Blend alpha
                            buffer[i >> 2] = bytemuck::cast(
                                tiny_skia::ColorU8::from_rgba(
                                    image.data[i + 2],
                                    image.data[i + 1],
                                    image.data[i],
                                    image.data[i + 3],
                                )
                                .premultiply(),
                            );

                            i += 4;
                        }
                    }
                }
                cosmic_text::SwashContent::SubpixelMask => {
                    // TODO
                }
            }

            let _ = entry.insert((buffer, image.placement));
        }

        let _ = self.recently_used.insert(key);

        self.entries.get(&key).map(|(buffer, placement)| {
            (bytemuck::cast_slice(buffer.as_slice()), *placement)
        })
    }

    pub fn trim(&mut self) {
        if self.trim_count > Self::TRIM_INTERVAL
            || self.recently_used.len() >= Self::CAPACITY_LIMIT
        {
            self.entries
                .retain(|key, _| self.recently_used.contains(key));

            self.recently_used.clear();

            self.entries.shrink_to(Self::CAPACITY_LIMIT);
            self.recently_used.shrink_to(Self::CAPACITY_LIMIT);

            self.trim_count = 0;
        } else {
            self.trim_count += 1;
        }
    }
}


#[cfg(test)]
mod raster_tests {
    use super::*;

    fn key(id: u16, x: f32) -> cosmic_text::CacheKey {
        cosmic_text::CacheKey::new(
            cosmic_text::fontdb::ID::dummy(),
            id,
            14.0,
            (x, 0.0),
            cosmic_text::Weight::NORMAL,
            cosmic_text::CacheKeyFlags::empty(),
        ).0
    }

    fn mask() -> cosmic_text::SwashImage {
        let mut image = cosmic_text::SwashImage::new();
        image.placement.width = 3;
        image.placement.height = 1;
        image.data = vec![0, 127, 255];
        image
    }

    #[test]
    fn reuses_coverage_across_colors_without_changing_premultiplied_pixels() {
        let mut cache = GlyphCache::new();
        let id = key(42, 0.0);
        let _ = cache.rasters.get(id, |_| Some(mask())).unwrap();
        let mut fonts = cosmic_text::FontSystem::new_with_fonts([]);
        for [r, g, b] in [[3, 96, 255], [250, 45, 20], [3, 96, 255]] {
            let (pixels, placement) = cache.allocate(
                id, Color::from_rgb8(r, g, b), &mut fonts,
            ).expect("dummy font must use cached raster");
            assert_eq!((placement.width, placement.height), (3, 1));
            for (pixel, a) in pixels.chunks_exact(4).zip([0, 127, 255]) {
                let expected = tiny_skia::ColorU8::from_rgba(b, g, r, a).premultiply();
                assert_eq!(pixel, bytemuck::bytes_of(&expected));
            }
        }
        assert_eq!(cache.rasters.order.len(), 1);
        assert_eq!(cache.entries.len(), 2);
    }

    #[test]
    fn bounds_raster_storage_and_respects_subpixel_keys_and_misses() {
        let mut cache = Rasters::default();
        let first = key(0, 0.0);
        assert!(cache.get(first, |_| None).is_none());
        for i in 0..Rasters::LIMIT {
            let _ = cache.get(key(i as u16, 0.0), |_| Some(mask())).unwrap();
        }
        let _ = cache.get(first, |_| panic!("expected hit")).unwrap();
        let _ = cache.get(key(0, 0.5), |_| Some(mask())).unwrap();
        assert!(cache.get(first, |_| None).is_none());
        let _ = cache.get(key(1, 0.0), |_| panic!("evicted too much")).unwrap();
        let big = key(1, 0.5);
        let image = cache.get(big, |_| {
            let mut image = mask();
            image.data.resize(Rasters::MAX_BYTES + 1, 0);
            Some(image)
        }).unwrap();
        assert!(matches!(image, Cow::Owned(_)));
        assert!(cache.get(big, |_| None).is_none());
        assert_eq!(cache.order.len(), Rasters::LIMIT);
        assert_eq!(cache.swash.unwrap().image_cache.len(), Rasters::LIMIT);
    }
}
