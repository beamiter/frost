//! Iced accepts only one cursor per UserInterface::update call. A later move
//! in the same native batch must not retarget an earlier click or scroll.
use crate::core::{Event, event, mouse};
use crate::runtime::user_interface::State;
use smallvec::SmallVec;

pub(crate) fn needs_position(event: &Event) -> bool {
    matches!(
        event,
        Event::Mouse(
            mouse::Event::ButtonPressed(_)
                | mouse::Event::ButtonReleased(_)
                | mouse::Event::WheelScrolled { .. }
        ) | Event::Touch(_)
    )
}

/// Each boundary is an exclusive end in one window's ordered event slice.
/// Motion stays batched up to the next action and shares its cursor. The
/// common case (no actions, or one stationary click) needs no allocation.
#[derive(Default)]
pub(crate) struct Batches {
    ends: SmallVec<[(usize, mouse::Cursor); 4]>,
}

impl Batches {
    pub(crate) fn record(&mut self, end: usize, cursor: mouse::Cursor) {
        match self.ends.last_mut() {
            Some((last, position)) if *position == cursor => *last = end,
            _ => self.ends.push((end, cursor)),
        }
    }

    pub(crate) fn dispatch(
        mut self,
        events: &[Event],
        live: mouse::Cursor,
        mut update: impl FnMut(&[Event], mouse::Cursor) -> (State, Vec<event::Status>),
    ) -> (State, Vec<event::Status>) {
        // Iced also expects an empty update when only messages are pending.
        if self.ends.last().is_none_or(|&(end, _)| end < events.len()) {
            self.record(events.len(), live);
        }
        let mut groups = self.ends.into_iter();
        let (mut start, cursor) = groups.next().expect("at least one update");
        let (mut state, mut statuses) = update(&events[..start], cursor);
        for (end, cursor) in groups {
            // A disappearing overlay can stop dispatch early. Preserve that
            // prefix: appending later statuses would misalign key metadata.
            if statuses.len() != start {
                break;
            }
            let (next, part) = update(&events[start..end], cursor);
            statuses.extend(part);
            merge(&mut state, next);
            start = end;
        }
        (state, statuses)
    }
}

fn merge(state: &mut State, next: State) {
    match (state, next) {
        (slot, State::Outdated) => *slot = State::Outdated,
        (State::Outdated, _) => {}
        (
            State::Updated {
                mouse_interaction,
                redraw_request,
                input_method,
                has_layout_changed,
            },
            State::Updated {
                mouse_interaction: last,
                redraw_request: redraw,
                input_method: ime,
                has_layout_changed: layout,
            },
        ) => {
            *mouse_interaction = last;
            *redraw_request = (*redraw_request).min(redraw);
            input_method.merge(&ime);
            *has_layout_changed |= layout;
        }
    }
}

#[cfg(test)]
mod tests;
