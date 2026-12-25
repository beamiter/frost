// This harness exercises admission and release, leaving app probes unused.
#[allow(dead_code)]
#[path = "../src/image_budget.rs"]
mod image_budget;
use std::future::Future;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::task::{Context, Poll, Wake, Waker};
struct WakeCount(AtomicUsize);
impl Wake for WakeCount {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
#[test]
fn last_actual_frame_owner_wakes_one_admission_waiter_without_polling() {
    let budget = image_budget::ImageBudget::new(8);
    let cached = budget.handle_rgba(1, 1, || vec![211, 17, 37, 255]).unwrap();
    let old_frame = cached.clone();
    let counter = Arc::new(WakeCount(AtomicUsize::new(0)));
    let waker = Waker::from(Arc::clone(&counter));
    let mut context = Context::from_waker(&waker);
    let mut waiting = Box::pin(budget.wait_released());
    assert!(matches!(waiting.as_mut().poll(&mut context), Poll::Pending));
    drop(cached);
    assert_eq!(budget.stats().0, 4);
    assert_eq!(counter.0.load(Ordering::SeqCst), 0);
    assert!(matches!(waiting.as_mut().poll(&mut context), Poll::Pending));
    drop(old_frame);
    assert_eq!(budget.stats().0, 0);
    assert_eq!(counter.0.load(Ordering::SeqCst), 1);
    assert!(matches!(
        waiting.as_mut().poll(&mut context),
        Poll::Ready(())
    ));
    drop(waiting);
    let mut idle = std::pin::pin!(budget.wait_released());
    assert!(matches!(idle.as_mut().poll(&mut context), Poll::Pending));
    assert_eq!(counter.0.load(Ordering::SeqCst), 1);
    eprintln!(
        "JTC_RES003_WAKE {{\"actual_wakes\":{},\"current\":{},\"idle_pending\":true}}",
        counter.0.load(Ordering::SeqCst),
        budget.stats().0
    );
}
