//! A fullscreen wheel can survive text redraw, never an ownership or layout change.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Geometry {
    pub rows: usize,
    pub cols: usize,
    pub alternate: bool,
    pub raw: bool,
    pub scroll_offset: usize,
}
// The caller first validates the existing native mouse generation and measured
// PTY cell/pixel dimensions. Mouse reporting, live coordinates, foreground job,
// unmodified wheel and current input ownership are mandatory at dispatch too.
pub(crate) fn can_forward(
    old: Geometry,
    new: Geometry,
    same_authority: bool,
    live_codex_wheel: bool,
) -> bool {
    same_authority
        && live_codex_wheel
        && old.alternate
        && new.alternate
        && old.raw
        && new.raw
        && old.scroll_offset == 0
        && new.scroll_offset == 0
        && old.cols > 0
        && old.rows > 0
        && old.rows == new.rows
        && old.cols == new.cols
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn text_redraw_does_not_change_raw_alternate_wheel_coordinates() {
        let frame = Geometry {
            rows: 40,
            cols: 100,
            alternate: true,
            raw: true,
            scroll_offset: 0,
        };
        assert!(can_forward(frame, frame, true, true));
        assert!(!can_forward(frame, frame, false, true)); // tab, focus, mode or attachment handoff
        assert!(!can_forward(frame, frame, true, false)); // modifiers, stopped job or disabled mouse
        for changed in [
            Geometry { rows: 41, ..frame },
            Geometry { cols: 99, ..frame },
            Geometry {
                alternate: false,
                ..frame
            },
            Geometry {
                raw: false,
                ..frame
            },
            Geometry {
                scroll_offset: 1,
                ..frame
            },
        ] {
            assert!(!can_forward(frame, changed, true, true));
            assert!(!can_forward(changed, frame, true, true));
        }
    }
}
