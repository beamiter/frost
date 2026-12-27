//! Bounded compact search panels and one-shot measured result/feedback reveal.
use iced::advanced::widget::{self, operation, Id, Operation};
use iced::{Rectangle, Size, Task, Vector};

pub(crate) const PANEL_ID: &str = "block-search-panel";
pub(crate) const SCROLL_ID: &str = "block-search-compact-scroll";
pub(crate) const SELECTED_ID: &str = "block-search-selected";
pub(crate) const HIT_ID: &str = "block-search-hit";
pub(crate) const FEEDBACK_ID: &str = "block-search-feedback";
const REVEAL_MARGIN: f32 = 4.0;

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

/// Reveal a selected group with surrounding text in the same scroll area.
pub(crate) fn reveal_with_context<T: Send + 'static>(
    panel: &'static str,
    scroll: &'static str,
    selected: &'static str,
    context: f32,
) -> Task<T> {
    widget::operate(operation::scope(
        Id::new(panel),
        Reveal {
            scroll_id: Some(scroll),
            selected_id: Some(selected),
            context: Some(context),
            ..Reveal::default()
        },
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
    context: Option<f32>,
    content_height: f32,
    viewport: Option<(Rectangle, Vector)>,
    selected: Option<Rectangle>,
    hit: Option<Rectangle>,
    feedback: Option<Rectangle>,
}

impl<T: 'static> Operation<T> for Reveal {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<T>)) {
        operate(self);
    }

    fn container(&mut self, id: Option<&Id>, bounds: Rectangle) {
        if id == Some(&Id::new(self.selected_id.unwrap_or(SELECTED_ID))) {
            self.selected = Some(bounds);
        } else if id == Some(&Id::new(HIT_ID)) {
            self.hit = Some(bounds);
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
        content_bounds: Rectangle,
        translation: Vector,
        _state: &mut dyn operation::Scrollable,
    ) {
        if id == Some(&Id::new(self.scroll_id.unwrap_or(SCROLL_ID))) {
            self.viewport = Some((bounds, translation));
            self.content_height = content_bounds.height;
        }
    }

    fn finish(&self) -> operation::Outcome<T> {
        let Some((viewport, translation)) = self.viewport else {
            return operation::Outcome::None;
        };
        let Some(target) = self.selected.or(self.feedback) else {
            return operation::Outcome::None;
        };
        let offset = match (self.context, self.hit) {
            (Some(context), _) => context_offset(
                viewport,
                translation.y,
                target,
                self.content_height,
                context,
            ),
            (None, Some(hit)) if self.selected.is_some() => {
                // Prefer the whole group, but never let the preceding context
                // push the actual match out of a short viewport.
                let focus = if target.height > viewport.height {
                    hit
                } else {
                    target
                };
                context_offset(
                    viewport,
                    translation.y,
                    focus,
                    self.content_height,
                    REVEAL_MARGIN,
                )
            }
            _ => reveal_offset(viewport, translation.y, target),
        };
        match offset {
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

fn context_offset(
    viewport: Rectangle,
    offset: f32,
    target: Rectangle,
    content_height: f32,
    context: f32,
) -> Option<f32> {
    let start = target.y - viewport.y;
    let spare = viewport.height - target.height;
    let margin = context.max(0.0);
    let desired = if spare <= 0.0 {
        // Oversized changes must start on screen, even when moving backwards.
        start
    } else if spare <= 2.0 * margin {
        start - spare * 0.5
    } else {
        // Move only as far as needed to fit both context windows.
        offset.clamp(start - (spare - margin), start - margin)
    };
    let y = desired.clamp(0.0, (content_height - viewport.height).max(0.0));
    ((y - offset).abs() > 0.5).then_some(y)
}

fn reveal_offset(viewport: Rectangle, offset: f32, target: Rectangle) -> Option<f32> {
    let margin = REVEAL_MARGIN;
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
    fn context_moves_only_enough_to_keep_both_windows_visible() {
        let viewport = Rectangle::new(iced::Point::new(20.0, 60.0), Size::new(224.0, 200.0));
        let target = Rectangle {
            y: 460.0,
            height: 40.0,
            ..viewport
        };
        let reveal = |offset| context_offset(viewport, offset, target, 1000.0, 54.0);
        // The group starts at content y=400. Allow three 18px rows on each side.
        assert_eq!(reveal(0.0), Some(294.0));
        assert_eq!(reveal(700.0), Some(346.0));
        for offset in [294.0, 320.0, 346.0] {
            assert_eq!(reveal(offset), None);
        }
    }

    #[test]
    fn context_shrinks_for_tall_groups_and_stops_at_scroll_limits() {
        let viewport = Rectangle::new(iced::Point::new(20.0, 60.0), Size::new(224.0, 200.0));
        let reveal = |offset, y, height| {
            context_offset(
                viewport,
                offset,
                Rectangle {
                    y,
                    height,
                    ..viewport
                },
                1000.0,
                54.0,
            )
        };
        assert_eq!(reveal(0.0, 460.0, 160.0), Some(380.0));
        assert_eq!(reveal(700.0, 460.0, 300.0), Some(400.0));
        assert_eq!(reveal(400.0, 460.0, 300.0), None);
        assert_eq!(reveal(700.0, 66.0, 20.0), Some(0.0));
        assert_eq!(reveal(0.0, 66.0, 20.0), None);
        assert_eq!(reveal(0.0, 1030.0, 20.0), Some(800.0));
        assert_eq!(reveal(800.0, 1030.0, 20.0), None);
    }

    #[test]
    fn real_scroll_operation_reveals_selection_or_feedback_and_keeps_query_fixed() {
        use crate::test_renderer::{software_renderer, HeadlessRenderer};
        use iced::advanced::{layout, widget::Tree, Layout};
        use iced::widget::{column, container, scrollable, Space};
        use iced::Length;

        let renderer = software_renderer();
        for (panel_id, scroll_id, selected_id, target_id, neighbor_height) in [
            (PANEL_ID, SCROLL_ID, SELECTED_ID, SELECTED_ID, None),
            (PANEL_ID, SCROLL_ID, SELECTED_ID, FEEDBACK_ID, None),
            // 108px viewport: one group fits exactly, the other hides its
            // match completely if the group is aligned at the top.
            (PANEL_ID, SCROLL_ID, SELECTED_ID, SELECTED_ID, Some(34_u32)),
            (PANEL_ID, SCROLL_ID, SELECTED_ID, SELECTED_ID, Some(140)),
            (
                crate::HISTORY_PICKER_PANEL_ID,
                crate::HISTORY_PICKER_LIST_ID,
                crate::HISTORY_PICKER_SELECTED_ID,
                crate::HISTORY_PICKER_SELECTED_ID,
                None,
            ),
            (
                "block-menu-panel",
                "block-menu-scroll",
                "block-menu-selected",
                "block-menu-selected",
                None,
            ),
        ] {
            let target: iced::Element<'_, (), iced::Theme, HeadlessRenderer> = match neighbor_height
            {
                Some(height) => column![
                    Space::new().height(height),
                    container(Space::new().height(40)).id(HIT_ID),
                    Space::new().height(height),
                ]
                .into(),
                None => Space::new().height(40).into(),
            };
            let mut element: iced::Element<'_, (), iced::Theme, HeadlessRenderer> = container(
                column![
                    container(Space::new().height(28)).id("query"),
                    scrollable(column![
                        Space::new().height(160),
                        container(target).id(target_id),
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
            let group = measured.selected.or(measured.feedback).unwrap();
            assert_eq!(measured.hit.is_some(), neighbor_height.is_some());
            let target = if neighbor_height == Some(140) {
                assert!(group.height > viewport.height);
                measured.hit.unwrap()
            } else {
                group
            };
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
