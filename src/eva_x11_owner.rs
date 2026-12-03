//! Explicit native X11 startup tied to Iced's original live owner window.
#[path = "eva_x11_pin.rs"]
mod policy;
use companion_host::{NativeX11Startup, SharedHost};
use iced::window;
use policy::{Action, Pin, Source};
use std::time::{Duration, Instant};

pub(super) fn requested() -> bool {
    cfg!(target_os = "linux") && std::env::var("EVA_COMPANION_X11_LOSS").as_deref() == Ok("1")
}
pub(super) struct Owner {
    startup: Option<NativeX11Startup>,
    window: Option<window::Id>,
    deadline: Option<Instant>,
    wake: Option<Instant>,
    pin: Pin,
}
impl Owner {
    pub(super) fn new(startup: NativeX11Startup) -> Self {
        Self {
            startup: Some(startup),
            window: None,
            deadline: None,
            wake: None,
            pin: Pin::default(),
        }
    }
    pub(super) fn wake_at(&self) -> Option<Instant> {
        self.wake
    }
    pub(super) fn cancel(&mut self) {
        self.startup = None;
        self.wake = None;
        self.pin.cancel();
    }
    pub(super) fn poll(&mut self, host: &mut SharedHost, window: Option<window::Id>) {
        if self.pin.stopped() {
            return;
        }
        let Some(id) = window else {
            if self.window.is_some() {
                self.cancel();
                host.abandon_native_surface();
            }
            return;
        };
        if self.window.is_some_and(|old| old != id) {
            self.cancel();
            host.abandon_native_surface();
            return;
        }
        self.window = Some(id);
        let now = Instant::now();
        let deadline = *self.deadline.get_or_insert(now + Duration::from_secs(5));
        let source =
            iced_winit::ime_control::native_x11_source(id).map(|(identity, native)| match native {
                Some((xid, mapped)) => Source::X11 {
                    identity,
                    xid: u32::try_from(xid).unwrap_or(0),
                    mapped,
                },
                None => Source::Other,
            });
        match self.pin.observe(source, now >= deadline) {
            Action::Wait => self.wake = Some(now + Duration::from_millis(30)),
            Action::Claim(xid) => {
                if !self.startup.take().is_some_and(|s| s.resolve(Some(xid))) {
                    self.cancel();
                    host.abandon_native_surface();
                } else {
                    self.wake = Some(now + Duration::from_millis(250));
                }
            }
            Action::Ordinary => {
                self.wake = None;
                if !self.startup.take().is_some_and(|s| s.resolve(None)) {
                    self.cancel();
                    host.abandon_native_surface();
                }
            }
            Action::Keep => self.wake = self.wake.map(|_| now + Duration::from_millis(250)),
            Action::Stop => {
                self.cancel();
                host.abandon_native_surface();
            }
        }
    }
}
