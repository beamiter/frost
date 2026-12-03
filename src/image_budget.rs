//! RGBA handle-pixel charges follow the actual shared Iced Bytes owner.
use iced::advanced::{graphics::core::Bytes, image::Handle};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[derive(Clone)]
pub(crate) struct ImageBudget(Arc<State>);
struct State {
    limit: usize,
    current: AtomicUsize,
    #[cfg(any(test, feature = "image-budget-probe"))]
    peak: AtomicUsize,
    #[cfg(any(test, feature = "image-budget-probe"))]
    refused: AtomicUsize,
    released: tokio::sync::Notify,
}
struct Lease {
    state: Arc<State>,
    bytes: usize,
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.state.current.fetch_sub(self.bytes, Ordering::AcqRel);
        self.state.released.notify_one();
    }
}
struct Pixels {
    pixels: Vec<u8>,
    _lease: Lease,
}
impl AsRef<[u8]> for Pixels {
    fn as_ref(&self) -> &[u8] {
        &self.pixels
    }
}
impl ImageBudget {
    pub fn new(limit: usize) -> Self {
        Self(Arc::new(State {
            limit,
            current: AtomicUsize::new(0),
            #[cfg(any(test, feature = "image-budget-probe"))]
            peak: AtomicUsize::new(0),
            #[cfg(any(test, feature = "image-budget-probe"))]
            refused: AtomicUsize::new(0),
            released: tokio::sync::Notify::new(),
        }))
    }
    pub fn handle_rgba(
        &self,
        width: u32,
        height: u32,
        allocate: impl FnOnce() -> Vec<u8>,
    ) -> Option<Handle> {
        let bytes = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        #[allow(
            deprecated,
            reason = "Keep the atomic API available to pre-1.100 toolchains"
        )]
        let acquired =
            self.0
                .current
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                    current
                        .checked_add(bytes)
                        .filter(|total| *total <= self.0.limit)
                });
        let Ok(_before) = acquired else {
            #[cfg(any(test, feature = "image-budget-probe"))]
            self.0.refused.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        #[cfg(any(test, feature = "image-budget-probe"))]
        self.0.peak.fetch_max(_before + bytes, Ordering::Relaxed);
        let lease = Lease {
            state: Arc::clone(&self.0),
            bytes,
        };
        let pixels = allocate();
        if pixels.len() != bytes {
            return None;
        }
        Some(Handle::from_rgba(
            width,
            height,
            Bytes::from_owner(Pixels {
                pixels,
                _lease: lease,
            }),
        ))
    }
    /// Leave one complete-frame handoff of headroom in the owned-byte pool.
    pub fn frame_limit(&self, historical_frame_limit: usize) -> usize {
        historical_frame_limit.min(self.0.limit / 2)
    }
    pub async fn wait_released(&self) {
        self.0.released.notified().await;
    }
    #[cfg(any(test, feature = "image-budget-probe"))]
    pub fn stats(&self) -> (usize, usize, usize) {
        (
            self.0.current.load(Ordering::Acquire),
            self.0.peak.load(Ordering::Relaxed),
            self.0.refused.load(Ordering::Relaxed),
        )
    }
    #[cfg(feature = "image-budget-probe")]
    pub fn trace(&self) {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *ENABLED.get_or_init(|| std::env::var_os("JTERM_IMAGE_BUDGET_TRACE").is_some()) {
            let (current, peak, refused) = self.stats();
            eprintln!("JTERM_IMAGE_BUDGET {{\"scope\":\"shared_rgba_handle_pixels\",\"current\":{current},\"peak\":{peak},\"refused\":{refused}}}");
        }
    }
}
impl ImageBudget {
    #[cfg(not(feature = "image-budget-probe"))]
    #[inline]
    pub fn trace(&self) {}
}

/// Explicit feature-only native validation controls; ordinary builds do no probe I/O.
pub(crate) fn configured_limit(default: usize) -> usize {
    #[cfg(feature = "image-budget-probe")]
    {
        std::env::var("JTERM_IMAGE_BUDGET_BYTES")
            .ok()
            .and_then(|value| value.parse().ok())
            .filter(|value| *value > 0)
            .unwrap_or(default)
    }
    #[cfg(not(feature = "image-budget-probe"))]
    {
        default
    }
}
#[cfg(feature = "image-budget-probe")]
pub(crate) fn borrow_probe_command() -> Option<bool> {
    static PATH: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    let path = PATH
        .get_or_init(|| std::env::var_os("JTERM_IMAGE_BORROW_PROBE").map(Into::into))
        .as_ref()?;
    match std::fs::read_to_string(path).ok()?.trim() {
        "hold" => Some(true),
        "release" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn actual_iced_handle_clones_hold_charge_and_release_recovers_admission() {
        let budget = ImageBudget::new(8);
        assert_eq!(budget.frame_limit(256), 4);
        let cached = budget.handle_rgba(1, 1, || vec![211, 17, 37, 255]).unwrap();
        let old_frame = cached.clone();
        drop(cached);
        assert_eq!(budget.stats().0, 4);
        let latest = budget.handle_rgba(1, 1, || vec![19, 181, 73, 255]).unwrap();
        assert_eq!(budget.stats().0, 8);
        let allocated = std::cell::Cell::new(false);
        assert!(budget
            .handle_rgba(1, 1, || {
                allocated.set(true);
                vec![0; 4]
            })
            .is_none());
        assert!(
            !allocated.get(),
            "quota refusal must precede the RGBA allocation"
        );
        drop(old_frame);
        assert_eq!(budget.stats().0, 4);
        let recovered = budget.handle_rgba(1, 1, || vec![23, 53, 211, 255]).unwrap();
        assert_eq!(budget.stats(), (8, 8, 1));
        drop(latest);
        drop(recovered);
        eprintln!("JTC_RES003_LEASE {{\"scope\":\"actual_iced_rgba_handle_clones\",\"final_current\":{},\"peak\":{},\"refused\":{}}}", budget.stats().0, budget.stats().1, budget.stats().2);
        assert_eq!(
            budget.stats().0,
            0,
            "last actual handle owner releases its charge"
        );
    }
    #[test]
    fn rgba_loader_and_buffer_clones_share_the_same_lease() {
        let budget = ImageBudget::new(8);
        let handle = budget.handle_rgba(1, 1, || vec![211, 17, 37, 255]).unwrap();
        let decoded = iced::advanced::graphics::image::load(&handle).unwrap();
        let copy = decoded.clone();
        assert_eq!(decoded.as_raw().as_ptr(), copy.as_raw().as_ptr());
        drop(handle);
        drop(decoded);
        assert_eq!(
            budget.stats().0,
            4,
            "decoder's shared Bytes remains the owner"
        );
        assert_eq!(copy.get_pixel(0, 0).0, [211, 17, 37, 255]);
        drop(copy);
        assert_eq!(budget.stats().0, 0);
        eprintln!(
            "JTC_RES003_LOADER {{\"same_pixel_pointer\":true,\"final_current\":0,\"peak\":{}}}",
            budget.stats().1
        );
    }
}
