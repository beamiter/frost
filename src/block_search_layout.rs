//! Bounded compact search panels and one-shot measured result/feedback reveal.
use iced::advanced::widget::{self, operation, Id, Operation};
use iced::{Rectangle, Size, Task, Vector};

pub(crate) const PANEL_ID: &str = "block-search-panel";
pub(crate) const SCROLL_ID: &str = "block-search-compact-scroll";
pub(crate) const SELECTED_ID: &str = "block-search-selected";
pub(crate) const FEEDBACK_ID: &str = "block-search-feedback";

pub(crate) fn panel_size(window: Size) -> Size {
    Size::new(
        (window.width - 32.0).clamp(1.0, 720.0),
        (window.height - 32.0).clamp(1.0, 560.0),
    )
}

pub(crate) fn compact(panel: Size, font_size: f32) -> bool {
    // The browser has seven count chips and bulk presentation controls. Large
    // type or wrapped controls need one measured scroll area below the query;
    // reserving their height above a second list would starve the results.
    let scale = (font_size / 14.0).max(1.0);
    panel.height < 500.0 * scale || panel.width < 560.0 * scale
}

/// Run only after an explicit query, navigation, filter, rebuild or resize.
/// Manual scrolling and ordinary redraws never schedule this operation.
pub(crate) fn reveal<T: Send + 'static>() -> Task<T> {
    reveal_target(PANEL_ID, SCROLL_ID, SELECTED_ID)
}

pub(crate) fn reveal_target<T: Send + 'static>(
    panel: &'static str,
    scroll: &'static str,
    selected: &'static str,
) -> Task<T> {
    widget::operate(operation::scope(
        Id::new(panel),
        reveal_operation(scroll, selected),
    ))
}

pub(crate) fn reveal_operation<T: 'static>(
    scroll: &'static str,
    selected: &'static str,
) -> impl Operation<T> {
    Reveal {
        scroll_id: Some(scroll),
        selected_id: Some(selected),
        ..Reveal::default()
    }
}

#[derive(Default)]
struct Reveal {
    scroll_id: Option<&'static str>,
    selected_id: Option<&'static str>,
    viewport: Option<(Rectangle, Vector)>,
    selected: Option<Rectangle>,
    feedback: Option<Rectangle>,
}

impl<T: 'static> Operation<T> for Reveal {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<T>)) {
        operate(self);
    }

    fn container(&mut self, id: Option<&Id>, bounds: Rectangle) {
        if id == Some(&Id::new(self.selected_id.unwrap_or(SELECTED_ID))) {
            self.selected = Some(bounds);
        } else if id == Some(&Id::new(FEEDBACK_ID)) {
            self.feedback = Some(bounds);
        }
    }

    fn focusable(
        &mut self,
        id: Option<&Id>,
        bounds: Rectangle,
        _state: &mut dyn operation::Focusable,
    ) {
        if self
            .selected_id
            .is_some_and(|selected| id == Some(&Id::new(selected)))
        {
            self.selected = Some(bounds);
        }
    }

    fn scrollable(
        &mut self,
        id: Option<&Id>,
        bounds: Rectangle,
        _content_bounds: Rectangle,
        translation: Vector,
        _state: &mut dyn operation::Scrollable,
    ) {
        if id == Some(&Id::new(self.scroll_id.unwrap_or(SCROLL_ID))) {
            self.viewport = Some((bounds, translation));
        }
    }

    fn finish(&self) -> operation::Outcome<T> {
        let Some((viewport, translation)) = self.viewport else {
            return operation::Outcome::None;
        };
        let Some(target) = self.selected.or(self.feedback) else {
            return operation::Outcome::None;
        };
        match reveal_offset(viewport, translation.y, target) {
            Some(y) => operation::Outcome::Chain(Box::new(operation::scrollable::scroll_to(
                Id::new(self.scroll_id.unwrap_or(SCROLL_ID)),
                operation::scrollable::AbsoluteOffset {
                    x: None,
                    y: Some(y),
                },
            ))),
            None => operation::Outcome::None,
        }
    }
}

fn reveal_offset(viewport: Rectangle, offset: f32, target: Rectangle) -> Option<f32> {
    let margin = 4.0;
    let top = target.y - offset;
    let bottom = target.y + target.height - offset;
    if top < viewport.y + margin || target.height + margin * 2.0 > viewport.height {
        Some((target.y - viewport.y - margin).max(0.0))
    } else if bottom > viewport.y + viewport.height - margin {
        Some((target.y + target.height - viewport.y - viewport.height + margin).max(0.0))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_panels_fit_the_window_without_changing_normal_size() {
        for window in [Size::new(280.0, 200.0), Size::new(160.0, 120.0)] {
            let panel = panel_size(window);
            assert!(panel.width + 32.0 <= window.width);
            assert!(panel.height + 32.0 <= window.height);
            assert!(compact(panel, 14.0));
        }
        assert_eq!(
            panel_size(Size::new(1280.0, 720.0)),
            Size::new(720.0, 560.0)
        );
        assert!(!compact(panel_size(Size::new(1280.0, 720.0)), 14.0));
        assert!(compact(Size::new(400.0, 560.0), 14.0));
        assert!(compact(Size::new(720.0, 560.0), 24.0));
    }

    #[test]
    fn reveal_keeps_visible_results_still_and_starts_oversized_feedback_at_top() {
        let viewport = Rectangle::new(iced::Point::new(20.0, 60.0), Size::new(224.0, 108.0));
        let target = |y, height| Rectangle {
            y,
            height,
            ..viewport
        };
        assert_eq!(reveal_offset(viewport, 300.0, target(376.0, 38.0)), None);
        assert_eq!(
            reveal_offset(viewport, 0.0, target(400.0, 38.0)),
            Some(274.0)
        );
        assert_eq!(
            reveal_offset(viewport, 600.0, target(200.0, 38.0)),
            Some(136.0)
        );
        assert_eq!(
            reveal_offset(viewport, 0.0, target(200.0, 180.0)),
            Some(136.0)
        );
    }

    #[test]
    fn real_scroll_operation_reveals_selection_or_feedback_and_keeps_query_fixed() {
        use crate::test_renderer::{software_renderer, HeadlessRenderer};
        use iced::advanced::{layout, widget::Tree, Layout};
        use iced::widget::{column, container, scrollable, Space};
        use iced::Length;

        let renderer = software_renderer();
        for (panel_id, scroll_id, selected_id, target_id) in [
            (PANEL_ID, SCROLL_ID, SELECTED_ID, SELECTED_ID),
            (PANEL_ID, SCROLL_ID, SELECTED_ID, FEEDBACK_ID),
            (
                crate::HISTORY_PICKER_PANEL_ID,
                crate::HISTORY_PICKER_LIST_ID,
                crate::HISTORY_PICKER_SELECTED_ID,
                crate::HISTORY_PICKER_SELECTED_ID,
            ),
            (
                "block-menu-panel",
                "block-menu-scroll",
                "block-menu-selected",
                "block-menu-selected",
            ),
        ] {
            let mut element: iced::Element<'_, (), iced::Theme, HeadlessRenderer> = container(
                column![
                    container(Space::new().height(28)).id("query"),
                    scrollable(column![
                        Space::new().height(160),
                        container(Space::new().height(40)).id(target_id),
                        Space::new().height(200),
                    ])
                    .id(scroll_id)
                    .height(Length::Fill),
                ]
                .spacing(8),
            )
            .id(panel_id)
            .padding(12)
            .width(248)
            .height(168)
            .into();
            let mut tree = Tree::new(element.as_widget());
            let node = element.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, Size::new(280.0, 200.0)),
            );
            let mut apply = |mut op: Box<dyn Operation>| loop {
                element.as_widget_mut().operate(
                    &mut tree,
                    Layout::new(&node),
                    &renderer,
                    op.as_mut(),
                );
                match op.finish() {
                    operation::Outcome::Chain(next) => op = next,
                    _ => break,
                }
            };
            apply(Box::new(operation::scope(
                Id::new(panel_id),
                Reveal {
                    scroll_id: Some(scroll_id),
                    selected_id: Some(selected_id),
                    ..Reveal::default()
                },
            )));
            let mut measured = Reveal {
                scroll_id: Some(scroll_id),
                selected_id: Some(selected_id),
                ..Reveal::default()
            };
            element.as_widget_mut().operate(
                &mut tree,
                Layout::new(&node),
                &renderer,
                &mut measured,
            );
            let (viewport, translation) = measured.viewport.unwrap();
            let target = measured.selected.or(measured.feedback).unwrap();
            assert_eq!(viewport.y, 48.0); // Query + padding + gap never scroll.
            assert!(translation.y > 0.0);
            assert!(target.y - translation.y >= viewport.y);
            assert!(target.y + target.height - translation.y <= viewport.y + viewport.height);
            assert!(matches!(
                <Reveal as Operation<()>>::finish(&measured),
                operation::Outcome::None
            ));
        }
    }
}
