//! Divider presses win over terminal content overlapping a pane's edges.
//! Track a grab with each event's position and release, even within one batch.
use iced::advanced::widget::{tree, Operation, Tree};
use iced::advanced::{layout, mouse, overlay, renderer, Clipboard, Layout, Shell, Widget};
use iced::{touch, Element, Event, Length, Point, Rectangle, Size, Vector};
use jterm_core::pane_layout::{DividerId, PaneTree};

use crate::Message;

pub(crate) fn route<'a, Renderer: renderer::Renderer + 'a>(
    content: Element<'a, Message, iced::Theme, Renderer>,
    panes: Option<&'a PaneTree>,
    tab: usize,
    dragging: bool,
    layout_drag: Option<LayoutDrag>,
) -> Element<'a, Message, iced::Theme, Renderer> {
    Element::new(Surface {
        content,
        panes,
        tab,
        dragging,
        layout_drag,
    })
}

struct Surface<'a, Renderer> {
    content: Element<'a, Message, iced::Theme, Renderer>,
    panes: Option<&'a PaneTree>,
    tab: usize,
    dragging: bool,
    layout_drag: Option<LayoutDrag>,
}

#[derive(Clone, Copy)]
pub(crate) enum LayoutDrag {
    Pane,
    Tab,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pointer {
    Mouse,
    Touch(touch::Finger),
}

#[derive(Default)]
struct State {
    tab: usize,
    held: Option<Pointer>,
    last_click: Option<(DividerId, mouse::Click)>,
    pane_drop: PaneDrop,
}

#[derive(Default)]
enum PaneDrop {
    #[default]
    Outside,
    InPane,
    Released,
}

impl PaneDrop {
    fn event(
        &mut self,
        event: &Event,
        area: Rectangle,
        drag: LayoutDrag,
    ) -> Option<(Message, bool)> {
        if matches!(self, Self::Released) {
            return None;
        }
        match event {
            Event::Mouse(mouse::Event::CursorMoved { position })
            | Event::Touch(touch::Event::FingerMoved { position, .. }) => {
                if area.contains(*position) {
                    *self = Self::InPane;
                    let point = Point::new(position.x - area.x, position.y - area.y);
                    let message = match drag {
                        LayoutDrag::Pane => Message::PaneDragMove(point),
                        LayoutDrag::Tab => Message::TabDragMove(point),
                    };
                    Some((message, true))
                } else {
                    self.leave(drag)
                }
            }
            Event::Mouse(mouse::Event::CursorLeft)
            | Event::Touch(touch::Event::FingerLost { .. }) => self.leave(drag),
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
            | Event::Touch(touch::Event::FingerLifted { .. }) => {
                let drop_in_pane = matches!(self, Self::InPane);
                *self = Self::Released;
                // A release outside the panes remains available to the tab
                // strip, which can promote this pane into a tab.
                let message = match drag {
                    LayoutDrag::Pane => Message::PaneDragEnd,
                    LayoutDrag::Tab => Message::TabSplitDrop,
                };
                drop_in_pane.then_some((message, false))
            }
            _ => None,
        }
    }

    fn leave(&mut self, drag: LayoutDrag) -> Option<(Message, bool)> {
        if matches!(self, Self::InPane) {
            *self = Self::Outside;
            let message = match drag {
                LayoutDrag::Pane => Message::PaneDragLeavePaneArea,
                LayoutDrag::Tab => Message::TabDragLeavePaneArea,
            };
            Some((message, false))
        } else {
            None
        }
    }
}

/// Split children alternate between pane containers and divider widgets.
/// Use their measured bounds so the painted divider also owns its hit area.
fn divider_at(panes: &PaneTree, layout: Layout<'_>, point: Point) -> Option<DividerId> {
    let PaneTree::Split { children, .. } = panes else {
        return None;
    };
    for (slot, child) in layout.children().enumerate().skip(1).step_by(2) {
        if child.bounds().contains(point) {
            return Some(DividerId {
                path: Vec::new(),
                gap: slot / 2,
            });
        }
    }
    for (index, (pane, child)) in children
        .iter()
        .zip(layout.children().step_by(2))
        .enumerate()
    {
        if child.bounds().contains(point) {
            let mut divider = divider_at(pane, child.children().next()?, point)?;
            divider.path.insert(0, index);
            return Some(divider);
        }
    }
    None
}

impl State {
    fn move_to(&mut self, owner: Pointer, point: Point, area: Rectangle) -> Option<Message> {
        if self.held != Some(owner) {
            return None;
        }
        if area.contains(point) {
            Some(Message::DividerDragMove(Point::new(
                point.x - area.x,
                point.y - area.y,
            )))
        } else {
            self.release(owner)
        }
    }

    fn release(&mut self, owner: Pointer) -> Option<Message> {
        if self.held == Some(owner) {
            self.held = None;
            Some(Message::DividerDragEnd)
        } else {
            None
        }
    }

    fn press(
        &mut self,
        owner: Pointer,
        position: Point,
        divider: DividerId,
        shell: &mut Shell<'_, Message>,
    ) {
        if self.held.is_none() {
            self.held = Some(owner);
            let previous = self
                .last_click
                .as_ref()
                .filter(|(target, _)| *target == divider);
            let click = mouse::Click::new(
                position,
                mouse::Button::Left,
                previous.map(|(_, click)| *click),
            );
            shell.publish(Message::DividerDragStart(divider.clone()));
            if click.kind() == mouse::click::Kind::Double {
                shell.publish(Message::DividerEqualize(divider.clone()));
            }
            self.last_click = Some((divider, click));
        }
        shell.capture_event();
    }
}

impl<Renderer: renderer::Renderer> Widget<Message, iced::Theme, Renderer>
    for Surface<'_, Renderer>
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State {
            tab: self.tab,
            ..Default::default()
        })
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(self.content.as_widget())]
    }

    fn diff(&self, tree: &mut Tree) {
        let state = tree.state.downcast_mut::<State>();
        if state.tab != self.tab {
            *state = State {
                tab: self.tab,
                ..Default::default()
            };
        } else if !self.dragging {
            state.held = None;
        }
        if self.layout_drag.is_none() {
            state.pane_drop = PaneDrop::Outside;
        }
        tree.children[0].diff(self.content.as_widget());
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let area = layout.bounds();
        let press = match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                cursor.position().map(|point| (Pointer::Mouse, point))
            }
            Event::Touch(touch::Event::FingerPressed { id, position }) => {
                Some((Pointer::Touch(*id), *position))
            }
            _ => None,
        };
        if let Some((owner, point)) =
            press.filter(|(_, point)| self.layout_drag.is_none() && viewport.contains(*point))
        {
            if let Some(divider) = self
                .panes
                .and_then(|panes| divider_at(panes, layout, point))
            {
                state.press(owner, point, divider, shell);
                return;
            }
        }

        let action = match event {
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                state.move_to(Pointer::Mouse, *position, area)
            }
            Event::Mouse(
                mouse::Event::CursorLeft | mouse::Event::ButtonReleased(mouse::Button::Left),
            ) => state.release(Pointer::Mouse),
            Event::Touch(touch::Event::FingerMoved { id, position }) => {
                state.move_to(Pointer::Touch(*id), *position, area)
            }
            Event::Touch(
                touch::Event::FingerLifted { id, .. } | touch::Event::FingerLost { id, .. },
            ) => state.release(Pointer::Touch(*id)),
            Event::Window(iced::window::Event::Unfocused) => {
                state.held = None;
                state.last_click = None;
                None
            }
            _ => None,
        };
        if let Some(action) = action {
            shell.publish(action);
            shell.capture_event();
            return;
        }
        if let Some(drag) = self.layout_drag {
            if let Some((message, capture)) = state.pane_drop.event(event, area, drag) {
                shell.publish(message);
                if capture {
                    shell.capture_event();
                    return;
                }
            }
        }
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        if self.layout_drag.is_some() && cursor.is_over(layout.bounds()) {
            return mouse::Interaction::Grabbing;
        }
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn overlay<'a>(
        &'a mut self,
        tree: &'a mut Tree,
        layout: Layout<'a>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'a, Message, iced::Theme, Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_renderer::{software_renderer, HeadlessRenderer};
    use iced::widget::{column, container, mouse_area, row, Space};
    use jterm_core::pane_layout::Axis;

    #[test]
    fn pane_drop_honors_release_before_later_motion_and_allows_tab_promotion() {
        let area = Rectangle::new(Point::new(20.0, 10.0), Size::new(300.0, 100.0));
        let motion = |x, y| {
            Event::Mouse(mouse::Event::CursorMoved {
                position: Point::new(x, y),
            })
        };
        let release = Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left));
        let mut drop = PaneDrop::default();
        assert!(matches!(
            drop.event(&motion(150.0, 30.0), area, LayoutDrag::Pane),
            Some((Message::PaneDragMove(point), true)) if point == Point::new(130.0, 20.0)
        ));
        assert!(matches!(
            drop.event(&release, area, LayoutDrag::Pane),
            Some((Message::PaneDragEnd, false))
        ));
        assert!(drop
            .event(&motion(280.0, 30.0), area, LayoutDrag::Pane)
            .is_none());

        let mut drop = PaneDrop::InPane;
        assert!(matches!(
            drop.event(&motion(10.0, 30.0), area, LayoutDrag::Pane),
            Some((Message::PaneDragLeavePaneArea, false))
        ));
        assert!(drop.event(&release, area, LayoutDrag::Pane).is_none());

        let mut drop = PaneDrop::default();
        assert!(matches!(
            drop.event(&motion(290.0, 30.0), area, LayoutDrag::Tab),
            Some((Message::TabDragMove(point), true)) if point == Point::new(270.0, 20.0)
        ));
        assert!(matches!(
            drop.event(&release, area, LayoutDrag::Tab),
            Some((Message::TabSplitDrop, false))
        ));
        assert!(drop
            .event(&motion(150.0, 30.0), area, LayoutDrag::Tab)
            .is_none());
    }

    #[test]
    fn divider_uses_the_event_position_and_retires_before_later_batched_motion() {
        let panes = PaneTree::Split {
            axis: Axis::Vertical,
            ratios: vec![0.5, 0.5],
            children: vec![
                PaneTree::Split {
                    axis: Axis::Horizontal,
                    ratios: vec![0.5, 0.5],
                    children: vec![PaneTree::Leaf(0), PaneTree::Leaf(1)],
                },
                PaneTree::Leaf(2),
            ],
        };
        let child =
            mouse_area(Space::new().width(57).height(46)).on_press(Message::PaneDragStart(0));
        let first = column![
            child,
            Space::new().width(57).height(6),
            Space::new().width(57).height(48),
        ];
        let view = row![
            container(first),
            Space::new().width(6).height(100),
            container(Space::new().width(57).height(100)),
        ];
        let mut element = route::<HeadlessRenderer>(view.into(), Some(&panes), 1, false, None);
        let renderer = software_renderer();
        let mut tree = Tree::new(element.as_widget());
        let size = Size::new(120.0, 100.0);
        let origin = Point::new(30.0, 20.0);
        let node = element
            .as_widget_mut()
            .layout(&mut tree, &renderer, &layout::Limits::new(size, size))
            .move_to(origin);
        let area = Rectangle::new(origin, size);
        let press = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
        let release = Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left));
        let motion = |x, y| {
            Event::Mouse(mouse::Event::CursorMoved {
                position: Point::new(x, y),
            })
        };
        let mut messages = Vec::new();
        let mut event = |event, cursor| {
            let mut shell = Shell::new(&mut messages);
            element.as_widget_mut().update(
                &mut tree,
                &event,
                Layout::new(&node),
                cursor,
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &area,
            );
            shell.is_event_captured()
        };
        let divider_cursor = mouse::Cursor::Available(Point::new(55.0, 69.0));
        assert!(!event(press.clone(), divider_cursor.levitate()));
        assert!(event(press.clone(), divider_cursor));
        let latest = mouse::Cursor::Available(Point::new(55.0, 43.0));
        assert!(event(motion(55.0, 83.0), latest));
        assert!(event(release, latest));
        assert!(!event(motion(55.0, 43.0), latest));
        assert!(event(press, latest));
        assert!(matches!(
            messages.as_slice(),
            [Message::DividerDragStart(divider), Message::DividerDragMove(local), Message::DividerDragEnd, Message::PaneDragStart(0)]
                if divider.path == [0] && divider.gap == 0 && *local == Point::new(25.0, 63.0)
        ));
    }
}
