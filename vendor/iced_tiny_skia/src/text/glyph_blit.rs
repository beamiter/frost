// Integer, unit-opacity glyphs use Tiny Skia 0.11's SourceOver
// rounding. Keep masks, fractional opacity and edge clipping on its painter.
pub(super) fn blit(
    dest: &mut tiny_skia::PixmapMut<'_>,
    glyph: tiny_skia::PixmapRef<'_>,
    x: i32,
    y: i32,
) -> bool {
    if x < 0
        || y < 0
        || (x as u32)
            .checked_add(glyph.width())
            .is_none_or(|end| end > dest.width())
        || (y as u32)
            .checked_add(glyph.height())
            .is_none_or(|end| end > dest.height())
    {
        return false;
    }
    let stride = dest.width() as usize * 4;
    let width = glyph.width() as usize * 4;
    let start = y as usize * stride + x as usize * 4;
    let rows = dest.data_mut()[start..].chunks_mut(stride);
    for (src, dst) in glyph.data().chunks_exact(width).zip(rows) {
        for (s, d) in src.chunks_exact(4).zip(dst[..width].chunks_exact_mut(4)) {
            match s[3] {
                0 => (),
                255 => d.copy_from_slice(s),
                alpha => {
                    let inv = 255 - u16::from(alpha);
                    for i in 0..4 {
                        d[i] = s[i] + ((u16::from(d[i]) * inv + 127) / 255) as u8;
                    }
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::{Pixmap, PixmapPaint, Transform};
    #[test]
    fn every_coverage_and_destination_byte_matches_source_over() {
        let mut source = Pixmap::new(256, 256).unwrap();
        let mut reference = source.clone();
        for (i, (s, d)) in source
            .pixels_mut()
            .iter_mut()
            .zip(reference.pixels_mut())
            .enumerate()
        {
            let a = (i / 256) as u8;
            let value = i as u8;
            *s = tiny_skia::ColorU8::from_rgba(0, 127, 255, a).premultiply();
            *d = tiny_skia::ColorU8::from_rgba(value, value, value, 255).premultiply();
        }
        let mut result = reference.clone();
        reference.draw_pixmap(
            0,
            0,
            source.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
        assert!(blit(&mut result.as_mut(), source.as_ref(), 0, 0));
        assert!(result.data() == reference.data());
    }

    #[test]
    fn matches_the_painter_on_premultiplied_ink_and_translucent_backgrounds() {
        for w in [1, 7, 15, 16, 17, 32] {
            let mut glyph = Pixmap::new(w, 256).unwrap();
            let mut expected = Pixmap::new(48, 262).unwrap();
            for (pixmap, seed) in [(&mut glyph, 31u32), (&mut expected, 251)] {
                for (i, pixel) in pixmap.pixels_mut().iter_mut().enumerate() {
                    let n = (i as u32).wrapping_mul(seed);
                    *pixel =
                        tiny_skia::ColorU8::from_rgba(n as u8, (n >> 3) as u8, 222, (n * 11) as u8)
                            .premultiply();
                }
            }
            let mut actual = expected.clone();
            assert!(!blit(&mut actual.as_mut(), glyph.as_ref(), -1, 0));
            assert!(!blit(&mut actual.as_mut(), glyph.as_ref(), 0, 7));
            for (x, y) in [(0, 0), (3, 4), (48 - w as i32, 6)] {
                expected.draw_pixmap(
                    x,
                    y,
                    glyph.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
                assert!(blit(&mut actual.as_mut(), glyph.as_ref(), x, y));
                let diff = actual
                    .data()
                    .iter()
                    .zip(expected.data())
                    .position(|(a, b)| a != b);
                assert_eq!(diff, None, "width {w}, position ({x}, {y})");
            }
        }
    }
}
