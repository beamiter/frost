//! Optional paint control for application updates that leave the view unchanged.

use std::cell::Cell;

thread_local! {
    static UNCHANGED: Cell<bool> = const { Cell::new(false) };
}

/// Opt the current update out of a redraw when it leaves the view unchanged.
///
/// The shell still applies tasks, rebuilds the interface, and tracks
/// subscriptions. A native event, an already requested frame, or any other
/// changed update in the same batch can still request a redraw.
pub fn unchanged() {
    UNCHANGED.set(true);
}

pub(crate) fn measure<T>(update: impl FnOnce() -> T) -> (T, bool) {
    let previous = UNCHANGED.replace(false);
    let result = update();
    let requests_redraw = !UNCHANGED.replace(previous);
    (result, requests_redraw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redraw_is_the_default_and_opt_out_is_scoped_to_one_update() {
        assert!(measure(|| ()).1);
        assert!(!measure(unchanged).1);
        assert!(measure(|| ()).1);
    }

    #[test]
    fn a_mixed_batch_keeps_the_normal_update_redraw() {
        let requests_redraw = [false, true, false].into_iter().fold(false, |redraw, changed| {
            let (_, update_redraw) = measure(|| {
                if !changed {
                    unchanged();
                }
            });
            redraw || update_redraw
        });
        assert!(requests_redraw);
    }
}
