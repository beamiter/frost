//! A synchronous scope around exactly one native WGPU presentation.
//! `true` requires VK_KHR_present_wait success for the ID attached to that
//! presentation. Queue submission, resource fences and timeouts never succeed.
//! This is producer publication evidence, not compositor/physical scanout.
use core::cell::Cell;

/// Typed output-order capability of a successfully configured Vulkan surface.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum SurfaceOutputOrder {
    NvidiaHardwareFifo,
}

#[derive(Clone, Copy)]
enum SurfaceObservation {
    Pending,
    Configuring,
    Configured(Option<SurfaceOutputOrder>),
    Invalid,
}

std::thread_local! {
    static SURFACE: Cell<Option<SurfaceObservation>> = const { Cell::new(None) };
}

/// Observe the actual Vulkan configuration made by one compositor operation.
/// No Vulkan call, multiple calls, and nested/failed configurations give no policy.
pub fn observe_surface<T>(configure: impl FnOnce() -> T) -> (T, Option<SurfaceOutputOrder>) {
    struct Reset(Option<SurfaceObservation>);
    impl Drop for Reset {
        fn drop(&mut self) {
            SURFACE.set(self.0.map(|_| SurfaceObservation::Invalid));
        }
    }
    let previous = SURFACE.replace(Some(SurfaceObservation::Pending));
    let _reset = Reset(previous);
    let result = configure();
    let policy = match (previous, SURFACE.get()) {
        (None, Some(SurfaceObservation::Configured(policy))) => policy,
        _ => None,
    };
    (result, policy)
}

pub(super) fn begin_surface_configuration() {
    if let Some(state) = SURFACE.get() {
        SURFACE.set(Some(match state {
            SurfaceObservation::Pending => SurfaceObservation::Configuring,
            _ => SurfaceObservation::Invalid,
        }));
    }
}

pub(super) fn configured_surface(policy: impl FnOnce() -> Option<SurfaceOutputOrder>) {
    match SURFACE.get() {
        Some(SurfaceObservation::Configuring) => {
            SURFACE.set(Some(SurfaceObservation::Configured(policy())));
        }
        Some(_) => SURFACE.set(Some(SurfaceObservation::Invalid)),
        None => {}
    }
}

pub(super) fn unconfigured_surface() {
    if SURFACE.get().is_some() {
        SURFACE.set(Some(SurfaceObservation::Invalid));
    }
}

#[derive(Clone, Copy, Default)]
struct State {
    calls: u32,
    complete: bool,
    submitted: bool,
    wait_for_completion: bool,
}
std::thread_local! { static SCOPE: Cell<Option<State>> = const { Cell::new(None) }; }

/// Run a single native present. Unknown/unsupported/failed/multiple presents
/// return false. A bounded driver wait is enabled only inside this scope.
pub fn observe<T>(present: impl FnOnce() -> T) -> (T, bool) {
    observe_kind(present, true)
}
/// Observe one successful vkQueuePresentKHR call only. This is NOT completed
/// presentation: Wayland callers still require the exact surface's real
/// wp_presentation presented event before acknowledging a native frame.
pub fn observe_submission<T>(present: impl FnOnce() -> T) -> (T, bool) {
    observe_kind(present, false)
}
fn observe_kind<T>(present: impl FnOnce() -> T, wait_for_completion: bool) -> (T, bool) {
    struct Reset(Option<State>);
    impl Drop for Reset {
        fn drop(&mut self) {
            SCOPE.set(self.0.map(|old| State {
                calls: u32::MAX,
                complete: false,
                submitted: false,
                wait_for_completion: old.wait_for_completion,
            }));
        }
    }
    let previous = SCOPE.replace(Some(State {
        wait_for_completion,
        ..State::default()
    }));
    let _reset = Reset(previous);
    let result = present();
    let known = previous.is_none()
        && SCOPE.get().is_some_and(|s| {
            s.calls == 1
                && if wait_for_completion {
                    s.complete
                } else {
                    s.submitted
                }
        });
    (result, known)
}
pub(super) fn begin() -> bool {
    SCOPE.with(|scope| match scope.get() {
        Some(mut state) => {
            state.calls = state.calls.saturating_add(1);
            state.complete = false;
            state.submitted = false;
            scope.set(Some(state));
            state.calls == 1 && state.wait_for_completion
        }
        None => false,
    })
}
pub(super) fn submitted() {
    SCOPE.with(|scope| {
        if let Some(mut state) = scope.get() {
            state.submitted = true;
            scope.set(Some(state));
        }
    });
}
pub(super) fn completed() {
    SCOPE.with(|scope| {
        if let Some(mut state) = scope.get() {
            state.complete = true;
            scope.set(Some(state));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIFO: Option<SurfaceOutputOrder> = Some(SurfaceOutputOrder::NvidiaHardwareFifo);

    fn configure() {
        begin_surface_configuration();
        configured_surface(|| FIFO);
    }

    #[test]
    fn only_one_successful_attempt_establishes_surface_order() {
        assert_eq!(observe_surface(|| 29), (29, None));
        assert_eq!(observe_surface(begin_surface_configuration), ((), None));
        assert_eq!(observe_surface(configure), ((), FIFO));
        assert_eq!(observe_surface(|| configured_surface(|| FIFO)), ((), None));
        assert_eq!(
            observe_surface(|| {
                configure();
                configure();
            }),
            ((), None)
        );
        assert_eq!(
            observe_surface(|| {
                configure();
                begin_surface_configuration();
            }),
            ((), None)
        );
        assert_eq!(
            observe_surface(|| {
                begin_surface_configuration();
                configure();
            }),
            ((), None)
        );
    }

    #[test]
    fn unconfigure_and_nested_scopes_do_not_leave_prior_proof() {
        assert_eq!(
            observe_surface(|| {
                configure();
                unconfigured_surface();
            }),
            ((), None)
        );
        assert_eq!(
            observe_surface(|| {
                unconfigured_surface();
                configure();
            }),
            ((), None)
        );
        assert_eq!(
            observe_surface(|| {
                configure();
                assert_eq!(observe_surface(configure), ((), None));
            }),
            ((), None)
        );
    }

    #[test]
    fn a_panicking_configure_clears_the_scope() {
        assert!(std::panic::catch_unwind(|| {
            observe_surface(|| {
                begin_surface_configuration();
                panic!("configuration failed");
            });
        })
        .is_err());
        assert_eq!(observe_surface(configure), ((), FIFO));
    }
    #[test]
    fn submission_is_distinct_from_completion_and_needs_exact_success() {
        assert!(!observe_submission(|| {}).1);
        assert!(
            !observe_submission(|| {
                begin();
            })
            .1
        );
        assert!(
            observe_submission(|| {
                assert!(!begin());
                submitted();
            })
            .1
        );
        assert!(
            !observe(|| {
                assert!(begin());
                submitted();
            })
            .1
        );
        assert!(
            !observe_submission(|| {
                begin();
                submitted();
                begin();
                submitted();
            })
            .1
        );
        assert!(
            !observe_submission(|| {
                begin();
                submitted();
                let _ = observe(|| {
                    begin();
                    completed();
                });
            })
            .1
        );
    }
    #[test]
    fn unknown_failed_multiple_nested_and_panicked_scopes_fail_closed() {
        assert!(!observe(|| {}).1);
        assert!(
            !observe(|| {
                assert!(begin());
            })
            .1
        );
        assert!(
            observe(|| {
                assert!(begin());
                completed();
            })
            .1
        );
        assert!(
            !observe(|| {
                begin();
                completed();
                begin();
                completed();
            })
            .1
        );
        assert!(
            !observe(|| {
                assert!(
                    !observe(|| {
                        begin();
                        completed();
                    })
                    .1
                );
            })
            .1
        );
        assert!(
            !observe(|| {
                begin();
                completed();
                let _ = observe(|| {
                    begin();
                    completed();
                });
            })
            .1
        );
        let _ = std::panic::catch_unwind(|| {
            observe(|| {
                begin();
                panic!("test");
            })
        });
        assert!(!observe(|| {}).1);
    }
}
