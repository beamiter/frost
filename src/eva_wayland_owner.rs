//! Run the challenge on Iced's real owner-window callback.
use super::Event;
use crate::Message;
use companion_host::{
    wayland_owner::{boottime_ns, GuestRegistration},
    SharedHost,
};
use iced::{window, Task};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Outcome {
    Sent,
    Retry,
    Unavailable,
}

#[derive(Default)]
pub(super) struct Registration {
    attempt: Option<Attempt>,
    sequence: u64,
}

struct Attempt {
    sequence: u64,
    window: window::Id,
    challenge: Arc<str>,
    deadline_ns: u64,
    guest: Arc<Mutex<Guest>>,
    pending: bool,
    retry_at: Option<Instant>,
}

struct Guest {
    live: bool,
    registration: Option<GuestRegistration>,
    // Compare the toolkit's live display and toplevel on each callback. These
    // stay on the callback side and never travel through an app message.
    origin: Option<(usize, usize)>,
}

impl Registration {
    pub(super) fn clear(&mut self) {
        if let Some(attempt) = self.attempt.take() {
            // Iced runs both the reducer and window callback on the owner loop.
            // Leave no guest behind for an outstanding Task to drop elsewhere.
            let mut guest = attempt.guest.lock().unwrap();
            guest.live = false;
            guest.registration = None;
        }
    }

    pub(super) fn retry_at(&self) -> Option<Instant> {
        self.attempt.as_ref()?.retry_at
    }

    pub(super) fn task(
        &mut self,
        host: &mut SharedHost,
        window_id: Option<window::Id>,
    ) -> Task<Message> {
        let Some((id, deadline_ns)) = window_id.zip(host.wayland_owner_challenge_deadline_ns())
        else {
            self.clear();
            return Task::none();
        };
        let Some(challenge) = host
            .wayland_owner_challenge()
            .filter(|_| before_deadline(deadline_ns))
        else {
            self.clear();
            return Task::none();
        };
        if self.attempt.as_ref().is_none_or(|attempt| {
            attempt.window != id
                || attempt.deadline_ns != deadline_ns
                || &*attempt.challenge != challenge
        }) {
            self.clear();
            let Some(sequence) = self.sequence.checked_add(1) else {
                return Task::none();
            };
            self.sequence = sequence;
            self.attempt = Some(Attempt {
                sequence: self.sequence,
                window: id,
                challenge: Arc::from(challenge),
                deadline_ns,
                guest: Arc::new(Mutex::new(Guest {
                    live: true,
                    registration: None,
                    origin: None,
                })),
                pending: false,
                retry_at: Some(Instant::now()),
            });
        }
        let attempt = self.attempt.as_mut().expect("matching live challenge");
        if attempt.pending || attempt.retry_at.is_none_or(|at| at > Instant::now()) {
            return Task::none();
        }
        attempt.pending = true;
        attempt.retry_at = None;
        let sequence = attempt.sequence;
        let challenge = Arc::clone(&attempt.challenge);
        let guest = Arc::clone(&attempt.guest);
        window::run(id, move |window| {
            register(window, &guest, &challenge, deadline_ns)
        })
        .map(move |outcome| Message::Eva(Event::WaylandOwnerRegistration(sequence, outcome)))
    }

    pub(super) fn complete(&mut self, host: &mut SharedHost, sequence: u64, outcome: Outcome) {
        let Some(attempt) = self
            .attempt
            .as_mut()
            .filter(|attempt| attempt.sequence == sequence)
        else {
            return;
        };
        attempt.pending = false;
        match outcome {
            Outcome::Sent => {
                host.wayland_owner_registration_sent(&attempt.challenge);
                self.clear();
            }
            Outcome::Retry if before_deadline(attempt.deadline_ns) => {
                attempt.retry_at = Some(Instant::now() + Duration::from_millis(30));
            }
            _ => {
                attempt.guest.lock().unwrap().registration = None;
            }
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.clear();
    }
}

fn before_deadline(deadline_ns: u64) -> bool {
    boottime_ns().is_some_and(|now| now < deadline_ns)
}

fn register(
    window: &dyn window::Window,
    guest: &Mutex<Guest>,
    challenge: &str,
    deadline_ns: u64,
) -> Outcome {
    use window::raw_window_handle::{RawDisplayHandle, RawWindowHandle};

    let Ok(mut guest) = guest.try_lock() else {
        return Outcome::Unavailable;
    };
    if !guest.live || !before_deadline(deadline_ns) {
        return Outcome::Unavailable;
    }
    let handles = window
        .display_handle()
        .ok()
        .zip(window.window_handle().ok());
    let Some((RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(surface))) =
        handles.map(|(display, surface)| (display.as_raw(), surface.as_raw()))
    else {
        return Outcome::Unavailable;
    };
    let origin = (
        display.display.as_ptr() as usize,
        surface.surface.as_ptr() as usize,
    );
    if guest.origin.is_some_and(|old| old != origin) {
        return Outcome::Unavailable;
    }
    guest.origin = Some(origin);
    // The current Iced owner-window callback retains the event loop and
    // toplevel throughout this call. Drop this cache on owner exit.
    let registration = guest
        .registration
        .get_or_insert_with(|| unsafe { GuestRegistration::new(display.display) });
    if !registration.poll_pending() || !before_deadline(deadline_ns) {
        return Outcome::Unavailable;
    }
    if unsafe { registration.register(surface.surface, challenge) }.is_some() {
        guest.registration = None;
        Outcome::Sent
    } else {
        Outcome::Retry
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::window::raw_window_handle::{
        DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle,
    };

    struct UnreadWindow;

    impl HasDisplayHandle for UnreadWindow {
        fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
            panic!("an invalid callback must not borrow the native display");
        }
    }

    impl HasWindowHandle for UnreadWindow {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            panic!("an invalid callback must not borrow the native surface");
        }
    }

    #[test]
    fn expired_or_cancelled_callback_does_not_borrow_native_handles() {
        let guest = Mutex::new(Guest {
            live: true,
            registration: None,
            origin: None,
        });
        assert!(matches!(
            register(&UnreadWindow, &guest, "expired", 0),
            Outcome::Unavailable
        ));
        guest.lock().unwrap().live = false;
        assert!(matches!(
            register(&UnreadWindow, &guest, "withdrawn", u64::MAX),
            Outcome::Unavailable
        ));
    }
}
