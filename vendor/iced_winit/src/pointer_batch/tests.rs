use super::*;
use crate::core::{InputMethod, Point, keyboard, touch, window::RedrawRequest};
use event::Status::{Captured, Ignored};
use mouse::Cursor::{Available, Unavailable};

const A: Point = Point::new(14.25, 30.0);
const B: Point = Point::new(92.0, 46.5);

fn moved(position: Point) -> Event {
    Event::Mouse(mouse::Event::CursorMoved { position })
}

fn down() -> Event {
    Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
}

fn up() -> Event {
    Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
}

fn updated(mouse_interaction: mouse::Interaction, redraw_request: RedrawRequest) -> State {
    State::Updated {
        mouse_interaction,
        redraw_request,
        input_method: InputMethod::Disabled,
        has_layout_changed: false,
    }
}

#[test]
fn moving_after_a_click_does_not_redirect_it_or_lose_its_redraw() {
    let events = [moved(A), down(), up(), moved(B)];
    assert_eq!(
        events.each_ref().map(needs_position),
        [false, true, true, false]
    );
    let mut batches = Batches::default();
    batches.record(2, Available(A));
    batches.record(3, Available(A));
    let mut calls = 0;
    let (state, statuses) = batches.dispatch(&events, Available(B), |batch, cursor| {
        calls += 1;
        if calls == 1 {
            assert_eq!(batch, &events[..3]);
            assert_eq!(cursor, Available(A));
            (
                updated(mouse::Interaction::Pointer, RedrawRequest::NextFrame),
                vec![Ignored, Captured, Captured],
            )
        } else {
            assert_eq!(batch, &events[3..]);
            assert_eq!(cursor, Available(B));
            (
                updated(mouse::Interaction::Text, RedrawRequest::Wait),
                vec![Ignored],
            )
        }
    });
    assert_eq!(calls, 2);
    assert_eq!(statuses, [Ignored, Captured, Captured, Ignored]);
    assert!(matches!(
        state,
        State::Updated {
            mouse_interaction: mouse::Interaction::Text,
            redraw_request: RedrawRequest::NextFrame,
            ..
        }
    ));
}

#[test]
fn press_before_motion_and_release_before_leave_keep_their_own_positions() {
    let events = [
        down(),
        moved(B),
        up(),
        Event::Mouse(mouse::Event::CursorLeft),
    ];
    let mut batches = Batches::default();
    batches.record(1, Available(A));
    batches.record(3, Available(B));
    let mut positions = Vec::new();
    let (state, statuses) = batches.dispatch(&events, Unavailable, |batch, cursor| {
        positions.extend(batch.iter().map(|_| cursor));
        let state = if cursor == Available(A) {
            State::Outdated
        } else {
            updated(mouse::Interaction::None, RedrawRequest::Wait)
        };
        (state, vec![Ignored; batch.len()])
    });
    assert_eq!(
        positions,
        [Available(A), Available(B), Available(B), Unavailable]
    );
    assert_eq!(statuses.len(), events.len());
    assert!(matches!(state, State::Outdated));
}

#[test]
fn wheel_touch_and_keyboard_keep_fifo_and_widget_status_alignment() {
    let events = [
        Event::Mouse(mouse::Event::WheelScrolled {
            delta: mouse::ScrollDelta::Lines { x: 0.0, y: -1.0 },
        }),
        Event::Keyboard(keyboard::Event::ModifiersChanged(
            keyboard::Modifiers::SHIFT,
        )),
        Event::Touch(touch::Event::FingerPressed {
            id: touch::Finger(1),
            position: B,
        }),
        moved(A),
    ];
    assert_eq!(
        events.each_ref().map(needs_position),
        [true, false, true, false]
    );
    let mut batches = Batches::default();
    batches.record(1, Available(A));
    batches.record(3, Available(B));
    let mut seen = Vec::new();
    let (_, statuses) = batches.dispatch(&events, Available(A), |batch, cursor| {
        seen.extend_from_slice(batch);
        let statuses = batch
            .iter()
            .map(|event| match event {
                Event::Mouse(mouse::Event::WheelScrolled { .. }) => {
                    assert_eq!(cursor, Available(A));
                    Captured
                }
                Event::Touch(_) => {
                    assert_eq!(cursor, Available(B));
                    Captured
                }
                _ => Ignored,
            })
            .collect();
        (
            updated(mouse::Interaction::None, RedrawRequest::Wait),
            statuses,
        )
    });
    assert_eq!(seen, events);
    assert_eq!(statuses, [Captured, Ignored, Captured, Ignored]);
}

#[test]
fn disappearing_overlay_cannot_shift_later_statuses_onto_an_unhandled_tail() {
    let events = [down(), up(), moved(B), down(), up(), moved(A)];
    let mut batches = Batches::default();
    batches.record(1, Available(A));
    batches.record(2, Available(A));
    batches.record(4, Available(B));
    batches.record(5, Available(B));
    let mut calls = 0;
    let (_, statuses) = batches.dispatch(&events, Available(A), |batch, _| {
        calls += 1;
        let statuses = match calls {
            1 => vec![Captured; batch.len()],
            2 => {
                assert!(batch.len() > 1);
                vec![Ignored]
            }
            _ => panic!("events after a short status vector must not be dispatched"),
        };
        (
            updated(mouse::Interaction::None, RedrawRequest::Wait),
            statuses,
        )
    });
    assert_eq!(calls, 2);
    assert_eq!(statuses, [Captured, Captured, Ignored]);
}

#[test]
fn empty_motion_only_and_stationary_batches_update_once() {
    for (events, ends) in [
        (vec![], vec![]),
        (vec![moved(A), moved(B)], vec![]),
        (vec![moved(B), down(), up(), down(), up()], vec![2, 3, 4, 5]),
    ] {
        let mut batches = Batches::default();
        for end in ends {
            batches.record(end, Available(B));
        }
        let mut calls = 0;
        let (_, statuses) = batches.dispatch(&events, Available(B), |batch, cursor| {
            calls += 1;
            assert_eq!(cursor, Available(B));
            assert_eq!(batch, events.as_slice());
            (
                updated(mouse::Interaction::None, RedrawRequest::Wait),
                vec![Ignored; batch.len()],
            )
        });
        assert_eq!(calls, 1);
        assert_eq!(statuses.len(), events.len());
    }
}
