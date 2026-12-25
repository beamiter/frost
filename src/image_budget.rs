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
    admissions: AtomicUsize,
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
struct Pixels<P> {
    pixels: P,
    _lease: Lease,
}
impl<P: AsRef<[u8]>> AsRef<[u8]> for Pixels<P> {
    fn as_ref(&self) -> &[u8] {
        self.pixels.as_ref()
    }
}
// Keep the decoder allocation alive directly. Bytes::from_owner requires
// AsRef<[u8]>, whereas an Arc<Vec<u8>> implements AsRef<Vec<u8>>.
struct SharedFrame(Arc<Vec<u8>>);
impl AsRef<[u8]> for SharedFrame {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}
impl ImageBudget {
    pub fn new(limit: usize) -> Self {
        Self(Arc::new(State {
            limit,
            current: AtomicUsize::new(0),
            admissions: AtomicUsize::new(0),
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
        self.handle_pixels(width, height, allocate)
    }
    pub fn handle_stream(&self, width: u32, height: u32, frame: Arc<Vec<u8>>) -> Option<Handle> {
        self.handle_pixels(width, height, || SharedFrame(frame))
    }
    fn handle_pixels<P: AsRef<[u8]> + Send + 'static>(
        &self,
        width: u32,
        height: u32,
        allocate: impl FnOnce() -> P,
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
        if pixels.as_ref().len() != bytes {
            return None;
        }
        self.0.admissions.fetch_add(1, Ordering::Relaxed);
        Some(Handle::from_rgba(
            width,
            height,
            Bytes::from_owner(Pixels {
                pixels,
                _lease: lease,
            }),
        ))
    }
    /// A same-sized frame can replace the last one without changing the
    /// byte count or scheduling another deadline.
    pub fn admissions(&self) -> usize {
        self.0.admissions.load(Ordering::Relaxed)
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
    fn streaming_bytes_alias_the_decoder_and_obey_the_handle_lease() {
        let budget = ImageBudget::new(4);
        let rgba = Arc::new(vec![10, 20, 30, 255]);
        let handle = budget.handle_stream(1, 1, rgba.clone()).unwrap();
        let copy = handle.clone();
        drop(handle);
        let Handle::Rgba { pixels, .. } = &copy else {
            panic!()
        };
        assert_eq!(pixels.as_ptr(), rgba.as_ptr());
        assert!(budget.handle_stream(1, 1, rgba.clone()).is_none());
        assert_eq!(budget.stats(), (4, 4, 1));
        drop(copy);
        assert_eq!(Arc::strong_count(&rgba), 1);
        assert!(budget.handle_stream(1, 1, Arc::new(vec![0])).is_none());
        assert_eq!(budget.stats(), (0, 4, 1));
    }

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

    #[test]
    #[ignore = "timing comparison, run explicitly without other load"]
    fn stream_handle_construction_benchmark() {
        use std::{hint::black_box, time::Instant};
        let frame = Arc::new(vec![157; 640 * 360 * 4]);
        let budget = ImageBudget::new(frame.len());
        let mut owned = Vec::with_capacity(200);
        let mut shared = Vec::with_capacity(200);
        for i in 0..220 {
            let start = Instant::now();
            let old = budget
                .handle_rgba(640, 360, || frame.as_slice().to_vec())
                .unwrap();
            let copy_time = start.elapsed();
            drop(black_box(old));
            let start = Instant::now();
            let new = budget.handle_stream(640, 360, frame.clone()).unwrap();
            let share_time = start.elapsed();
            drop(black_box(new));
            if i >= 20 {
                owned.push(copy_time.as_nanos());
                shared.push(share_time.as_nanos());
            }
        }
        owned.sort_unstable();
        shared.sort_unstable();
        assert_eq!(budget.stats(), (0, frame.len(), 0));
        eprintln!(
            "Iced 640x360, 200 frame handles (median,p95) in ns, copy {:?}, shared {:?}",
            (owned[99], owned[189]),
            (shared[99], shared[189])
        );
    }
}
