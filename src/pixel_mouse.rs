use jterm_engine::mouse::MousePosition;

/// Mouse mode and physical layout captured by a rendered widget callback.
/// Cell reporting also needs this fence when DPI changes keep the same grid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CallbackIdentity {
    pub generation: Option<u64>,
    pub size: Option<(usize, usize, u16, u16)>,
}

impl CallbackIdentity {
    pub fn is_current(
        self,
        generation: Option<u64>,
        size: Option<(usize, usize, u16, u16)>,
    ) -> bool {
        self.generation.is_some() && self.generation == generation && self.size == size
    }
}

/// Physical displacement inside the displayed cell and its true rendered pitch.
/// Preserve the pointer delta before normalizing by a fractional cell width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CellOffset {
    pub x: f64,
    pub y: f64,
    pub cell_width: f64,
    pub cell_height: f64,
}

impl CellOffset {
    pub fn from_logical(
        x: f64,
        y: f64,
        cell_width: f64,
        cell_height: f64,
        scale: f64,
    ) -> Option<Self> {
        if !scale.is_finite()
            || scale <= 0.0
            || !cell_width.is_finite()
            || cell_width <= 0.0
            || !cell_height.is_finite()
            || cell_height <= 0.0
            || !(0.0..cell_width).contains(&x)
            || !(0.0..cell_height).contains(&y)
        {
            return None;
        }
        let offset = Self {
            x: x * scale,
            y: y * scale,
            cell_width: cell_width * scale,
            cell_height: cell_height * scale,
        };
        (offset.cell_width.is_finite()
            && offset.cell_width > 0.0
            && offset.cell_height.is_finite()
            && offset.cell_height > 0.0)
            .then_some(offset)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PixelViewport {
    pub generation: u64,
    pub size: (usize, usize, u16, u16),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PixelPosition {
    pub viewport: PixelViewport,
    pub x: u32,
    pub y: u32,
}

impl PixelPosition {
    pub fn wire(self) -> MousePosition {
        MousePosition::Pixel {
            x: self.x,
            y: self.y,
        }
    }
}

impl PixelViewport {
    pub fn position(self, col: usize, row: usize, offset: CellOffset) -> Option<PixelPosition> {
        let (cols, rows, width, height) = self.size;
        let axis = |cell: usize, cells: usize, offset: f64, pitch: f64, pixels: u16| {
            if cell >= cells
                || !pitch.is_finite()
                || pitch <= 0.0
                || !(0.0..pitch).contains(&offset)
            {
                return None;
            }
            let last = u32::from(pixels.checked_sub(1)?);
            // The integer PTY extent is rounded for publication, not a new
            // continuous scale. Retain it only for identity and final clipping.
            let physical = cell as f64 * pitch + offset;
            physical
                .is_finite()
                .then(|| (physical.floor() as u32).min(last))
        };
        Some(PixelPosition {
            viewport: self,
            x: axis(col, cols, offset.x, offset.cell_width, width)?,
            y: axis(row, rows, offset.y, offset.cell_height, height)?,
        })
    }
}

/// Coordinate space selected by the widget that sent the event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ReportCoordinates {
    Cell,
    Pixel(Option<(PixelViewport, CellOffset)>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReportPosition {
    Cell(usize, usize),
    Pixel(PixelPosition),
}

impl ReportPosition {
    pub fn wire(self) -> MousePosition {
        match self {
            Self::Cell(column, row) => MousePosition::Cell { column, row },
            Self::Pixel(position) => position.wire(),
        }
    }

    pub fn same_space(self, other: Self) -> bool {
        match (self, other) {
            (Self::Cell(..), Self::Cell(..)) => true,
            (Self::Pixel(left), Self::Pixel(right)) => left.viewport == right.viewport,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn offset(x: f64, y: f64, cw: f64, ch: f64, scale: f64) -> CellOffset {
        CellOffset::from_logical(x, y, cw, ch, scale).unwrap()
    }
    #[test]
    fn callbacks_retire_after_mouse_mode_or_same_grid_dpi_changes() {
        let identity = CallbackIdentity {
            generation: Some(7),
            size: Some((80, 24, 640, 384)),
        };
        assert!(identity.is_current(Some(7), Some((80, 24, 640, 384))));
        assert!(!identity.is_current(Some(8), Some((80, 24, 640, 384))));
        assert!(!identity.is_current(Some(7), Some((80, 24, 960, 576))));
        assert!(!identity.is_current(Some(7), None));
        assert!(!identity.is_current(None, identity.size));
        assert!(!CallbackIdentity {
            generation: None,
            size: None
        }
        .is_current(None, None));
    }

    #[test]
    fn projected_live_cells_use_actual_rendered_pitch() {
        let view = PixelViewport {
            generation: 5,
            size: (3, 2, 49, 31),
        };
        let cw = 49.0 / 3.0;
        let ch = 31.0 / 2.0;
        assert_eq!(
            view.position(1, 1, offset(cw * 0.125, ch * 0.5, cw, ch, 1.0))
                .unwrap()
                .wire(),
            MousePosition::Pixel { x: 18, y: 23 }
        );
        assert_eq!(
            view.position(1, 1, offset(cw * 0.5, ch * 0.5, cw, ch, 1.0))
                .unwrap()
                .wire(),
            MousePosition::Pixel { x: 24, y: 23 }
        );
        assert!(view.position(3, 1, offset(0.0, 0.0, cw, ch, 1.0)).is_none());
    }
    #[test]
    fn one_native_device_pixel_advances_even_when_published_extent_rounds_down() {
        let cw = f64::from(17.0_f32 * 0.6);
        let ch = f64::from(17.0_f32 * 1.2);
        let view = PixelViewport {
            generation: 1,
            size: (55, 27, 561, 551),
        };
        for x in 0..10 {
            assert_eq!(
                view.position(0, 0, offset(x as f64, 0.0, cw, ch, 1.0))
                    .unwrap()
                    .x,
                x
            );
        }
    }
    #[test]
    fn genuine_fractional_positions_are_floored_not_rounded_or_snapped() {
        let view = PixelViewport {
            generation: 1,
            size: (55, 27, 561, 551),
        };
        for (x, expected) in [
            (0.25, 0),
            (0.75, 0),
            (0.999999999, 0),
            (1.000000001, 1),
            (1.75, 1),
            (2.75, 2),
        ] {
            assert_eq!(
                view.position(0, 0, offset(x, 0.0, 10.2, 20.4, 1.0))
                    .unwrap()
                    .x,
                expected
            );
        }
    }
    #[test]
    fn explicit_native_scale_preserves_subcell_geometry_after_live_row_projection() {
        let view = PixelViewport {
            generation: 7,
            size: (55, 27, 702, 689),
        };
        let position = view
            .position(3, 7, offset(0.5, 0.25, 10.2, 20.4, 1.25))
            .unwrap();
        assert_eq!((position.x, position.y), (38, 178));
        assert_eq!(position.viewport, view);
    }
    #[test]
    fn rounded_extent_caps_without_inventing_a_port_or_synthetic_scale() {
        let narrow = PixelViewport {
            generation: 1,
            size: (55, 27, 1, 1),
        };
        let wide = PixelViewport {
            generation: 2,
            size: (55, 27, 65535, 65535),
        };
        let value = offset(1.0, 0.5, 10.2, 20.4, 1.0);
        assert_eq!(narrow.position(0, 0, value).unwrap().x, 0);
        assert_eq!(wide.position(0, 0, value).unwrap().x, 1);
        assert!(
            !ReportPosition::Pixel(narrow.position(0, 0, value).unwrap())
                .same_space(ReportPosition::Pixel(wide.position(0, 0, value).unwrap()))
        );
    }
    #[test]
    fn invalid_raw_geometry_or_unmeasured_scale_is_not_admitted() {
        for scale in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(CellOffset::from_logical(0.0, 0.0, 10.2, 20.4, scale).is_none());
        }
        assert!(CellOffset::from_logical(f64::NAN, 0.0, 10.2, 20.4, 1.0).is_none());
        assert!(CellOffset::from_logical(10.2, 0.0, 10.2, 20.4, 1.0).is_none());
        assert!(PixelViewport {
            generation: 1,
            size: (55, 27, 0, 551)
        }
        .position(0, 0, offset(0.0, 0.0, 10.2, 20.4, 1.0))
        .is_none());
    }
}
