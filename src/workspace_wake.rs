//! Wake the existing Workspace poll after private catalog hints and typed replies.
use crate::Message;
use iced::{futures::stream, Subscription};
use jterm_core::{
    agent_task::AgentRuntimeManager,
    agent_workspace::{watch_native_catalog_hint, NativeCatalogWatch},
    runtime_wake::WakeSink,
};
use std::{
    hash::{Hash, Hasher},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Instant,
};
use tokio::sync::Notify;

#[derive(Clone)]
struct Pulse(Arc<Notify>);

impl Hash for Pulse {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0).hash(state);
    }
}

pub(crate) struct WorkspaceWake {
    pending_catalog: Arc<AtomicBool>,
    wake_for_refresh: Arc<AtomicBool>,
    pulse: Pulse,
    _watch: Option<NativeCatalogWatch>,
}

impl WorkspaceWake {
    pub(crate) fn attach(runtime: &AgentRuntimeManager) -> Option<Self> {
        if !runtime.needs_host_poll() {
            return None;
        }
        let pending_catalog = Arc::new(AtomicBool::new(false));
        let wake_for_refresh = Arc::new(AtomicBool::new(true));
        let pulse = Pulse(Arc::new(Notify::new()));
        let reply_pulse = pulse.0.clone();
        let reply_interest = wake_for_refresh.clone();
        runtime.set_hosted_reply_wake(WakeSink::new(move || {
            if reply_interest.load(Ordering::Acquire) {
                reply_pulse.notify_one();
            }
        }));
        let dirty = pending_catalog.clone();
        let marker_pulse = pulse.0.clone();
        let watch = watch_native_catalog_hint(WakeSink::new(move || {
            if !dirty.swap(true, Ordering::AcqRel) {
                marker_pulse.notify_one();
            }
        }));
        if let Err(error) = &watch {
            log::debug!("Workspace native catalog wake unavailable: {error}");
        }
        Some(Self {
            pending_catalog,
            wake_for_refresh,
            pulse,
            _watch: watch.ok(),
        })
    }

    pub(crate) fn take_catalog_hint(&self) -> bool {
        let changed = self.pending_catalog.swap(false, Ordering::AcqRel);
        if changed {
            self.wake_for_refresh.store(true, Ordering::Release);
        }
        changed
    }

    pub(crate) fn finish_poll(&self, refresh_pending: bool) {
        if !refresh_pending {
            self.wake_for_refresh.store(false, Ordering::Release);
        }
    }

    pub(crate) fn subscription(&self) -> Subscription<Message> {
        Subscription::run_with(self.pulse.clone(), |pulse: &Pulse| {
            stream::unfold(pulse.0.clone(), |ready| async move {
                ready.notified().await;
                Some((Message::TaskTick(Instant::now()), ready))
            })
        })
    }
}
