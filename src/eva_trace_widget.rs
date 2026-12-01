//! Record the original widget's clipped native draw without changing its state or input.
use crate::Message;
use iced::advanced::{layout, mouse, overlay, renderer, widget, Clipboard, Layout, Shell, Widget};
use iced::{Element, Event, Length, Rectangle, Renderer, Size, Theme, Vector};

pub(crate) struct Observed<'a, Drawn> {
    pub content: Element<'a, Message>,
    pub drawn: Drawn,
}

impl<Drawn: Fn()> Widget<Message, Theme, Renderer> for Observed<'_, Drawn> {
    fn tag(&self) -> widget::tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> widget::tree::State {
        self.content.as_widget().state()
    }

    fn children(&self) -> Vec<widget::Tree> {
        self.content.as_widget().children()
    }

    fn diff(&self, tree: &mut widget::Tree) {
        self.content.as_widget().diff(tree);
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(
        &mut self,
        tree: &mut widget::Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content.as_widget_mut().layout(tree, renderer, limits)
    }

    fn draw(
        &self,
        tree: &widget::Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content
            .as_widget()
            .draw(tree, renderer, theme, style, layout, cursor, viewport);
        if fully_visible(layout.bounds(), viewport) {
            (self.drawn)();
        }
    }

    fn operate(
        &mut self,
        tree: &mut widget::Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn widget::Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(tree, layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut widget::Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        self.content.as_widget_mut().update(
            tree, event, layout, cursor, renderer, clipboard, shell, viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &widget::Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.content
            .as_widget()
            .mouse_interaction(tree, layout, cursor, viewport, renderer)
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut widget::Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        self.content
            .as_widget_mut()
            .overlay(tree, layout, renderer, viewport, translation)
    }
}

fn fully_visible(bounds: Rectangle, viewport: &Rectangle) -> bool {
    // Intersecting reconstructs the size from two rounded coordinates.
    // A contained fractional widget can lose equality in that round trip.
    bounds.width > 0.0 && bounds.height > 0.0 && bounds.is_within(viewport)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_visibility_preserves_fractional_bounds_and_rejects_clipping() {
        let widget = Rectangle {
            x: 345.0,
            y: 468.0,
            width: 91.2,
            height: 25.0,
        };
        let viewport = Rectangle {
            x: 333.0,
            y: 46.0,
            width: 612.0,
            height: 462.0,
        };
        assert_ne!(widget.intersection(&viewport), Some(widget));
        assert!(fully_visible(widget, &viewport));
        assert!(fully_visible(widget, &widget));

        let clipped = Rectangle {
            height: 440.0,
            ..viewport
        };
        assert!(!fully_visible(widget, &clipped));
        assert!(!fully_visible(
            Rectangle {
                width: 0.0,
                ..widget
            },
            &viewport
        ));
        assert!(!fully_visible(
            Rectangle {
                height: 0.0,
                ..widget
            },
            &viewport
        ));
    }
}
