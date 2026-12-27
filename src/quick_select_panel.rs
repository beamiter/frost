//! Pointer actions belong to the displayed snapshot, query and marked set.
//! Keyboard actions instead use the live selection in the ordered key stream.
use crate::{
    command_palette::{MarkAction, MatchFormat, PaletteState},
    quick_select::QuickSelect,
    widget_identity_scope, Frost, Message,
};
use iced::{
    keyboard::{key::Named, Key, Modifiers},
    widget::{button, checkbox, row, text, tooltip},
    Alignment, Element, Length,
};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub(super) struct Batch {
    pub snapshot: Arc<()>,
    pub revision: Arc<()>,
    pub query: Arc<str>,
}

impl Batch {
    pub(super) fn capture(palette: &PaletteState) -> Self {
        Self {
            snapshot: palette.quick_epoch(),
            revision: palette.quick_revision(),
            query: palette.query().into(),
        }
    }
}

pub(super) fn mark_key(key: &Key, mods: Modifiers, selected: usize) -> Option<MarkAction> {
    match key {
        Key::Named(Named::Insert) if mods.is_empty() => Some(MarkAction::ToggleAt(selected)),
        Key::Character(c) if mods == Modifiers::CTRL && c.eq_ignore_ascii_case("m") => {
            Some(MarkAction::ToggleVisible)
        }
        Key::Character(c) if mods == Modifiers::CTRL && c.eq_ignore_ascii_case("r") => {
            Some(MarkAction::ToggleReview)
        }
        Key::Character(c) if mods == Modifiers::CTRL && c.eq_ignore_ascii_case("u") => {
            Some(MarkAction::Clear)
        }
        _ => None,
    }
}

/// Enter is owned by the palette. A modified Enter that is not an exact
/// copy chord must never fall back to copying the highlighted row.
pub(super) fn enter_copy(
    picker: &QuickSelect,
    selected: usize,
    mods: Modifiers,
    repeat: bool,
) -> Option<String> {
    if repeat {
        return None;
    }
    let format = if mods == (Modifiers::CTRL | Modifiers::ALT | Modifiers::SHIFT) {
        MatchFormat::Locations
    } else if mods == (Modifiers::CTRL | Modifiers::ALT) {
        MatchFormat::Args
    } else if mods == (Modifiers::CTRL | Modifiers::SHIFT) {
        MatchFormat::Paths
    } else if mods == Modifiers::SHIFT {
        MatchFormat::Json
    } else if mods == Modifiers::CTRL {
        MatchFormat::Lines
    } else if mods.is_empty() {
        return picker.copy_at(selected);
    } else {
        return None;
    };
    format.copy(picker)
}

fn selection_label(total: usize, visible: usize) -> String {
    if total == 0 {
        "Insert to mark".into()
    } else if total == visible {
        format!("{total} marked")
    } else {
        format!("{total} marked · {} hidden", total - visible)
    }
}

impl Frost {
    pub(super) fn quick_mark_box(
        &self,
        batch: &Batch,
        id: usize,
        marked: bool,
    ) -> Element<'static, Message> {
        let action = Message::QuickSelectMark(batch.clone(), MarkAction::ToggleRow(id));
        let control = checkbox(marked)
            .size(self.effective_font_size().clamp(15.0, 22.0))
            .on_toggle(move |_| action.clone());
        tooltip(
            control,
            if marked {
                "Unmark item (Insert)"
            } else {
                "Mark item (Insert)"
            },
            tooltip::Position::Right,
        )
        .style(self.popup_style())
        .into()
    }

    pub(super) fn quick_mark_controls(
        &self,
        picker: &QuickSelect,
        batch: &Batch,
        small: bool,
    ) -> Element<'static, Message> {
        let marked = picker.marked_count();
        let visible = picker.visible_marked_count();
        let all = visible != 0 && visible == picker.len();
        let review = picker.reviewing();
        let size = (self.effective_font_size() - 1.0).max(10.0);
        let mark =
            |label: &'static str, action, enabled: bool, hint: &'static str| {
                tooltip(
                    button(self.popup_text(label).size(size))
                        .padding([3, if small { 5 } else { 7 }])
                        .style(self.picker_control_style(
                            review && matches!(action, MarkAction::ToggleReview),
                        ))
                        .on_press_maybe(
                            enabled.then(|| Message::QuickSelectMark(batch.clone(), action)),
                        ),
                    hint,
                    tooltip::Position::Top,
                )
                .style(self.popup_style())
            };
        let narrow = self.win_size.width - 56.0 < 20.0 * size;
        let summary = self
            .popup_text(if review {
                if small {
                    "Filter paused"
                } else {
                    "Filter paused · edit to resume"
                }
                .to_owned()
            } else if narrow && marked > visible {
                format!("{visible}/{marked}")
            } else if narrow && marked > 0 {
                format!("{marked} ✓")
            } else if narrow {
                "Insert".to_owned()
            } else {
                selection_label(marked, visible)
            })
            .size(size)
            .wrapping(text::Wrapping::WordOrGlyph)
            .color(if marked == 0 {
                self.c_text_dim()
            } else {
                self.c_text()
            })
            .width(Length::Fill);
        let mut controls = row![summary];
        if !review {
            controls = controls.push(mark(
                match (small, all) {
                    (true, true) => "Unmark",
                    (true, false) => "Mark all",
                    (false, true) => "Unmark matches",
                    (false, false) => "Mark matches",
                },
                MarkAction::ToggleVisible,
                picker.len() != 0,
                "Toggle all current matches, keeping hidden marks (Ctrl+M)",
            ));
        }
        let controls = controls
            .push(mark(
                match (small, review) {
                    (true, true) => "Back",
                    (false, true) => "Back to filter",
                    (true, false) => "Review",
                    (false, false) => "Review marks",
                },
                MarkAction::ToggleReview,
                picker.can_toggle_review(),
                if review {
                    "Resume the paused filter (Ctrl+R)"
                } else {
                    "Review all marked items, including hidden ones (Ctrl+R)"
                },
            ))
            .push(mark(
                "Clear",
                MarkAction::Clear,
                marked > 0,
                "Clear all marks, including hidden items (Ctrl+U)",
            ))
            .spacing(6)
            .align_y(Alignment::Center);
        widget_identity_scope::scope(batch.revision.clone(), controls)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_marks_are_explicit_even_when_no_rows_match() {
        assert_eq!(selection_label(0, 0), "Insert to mark");
        assert_eq!(selection_label(1, 1), "1 marked");
        assert_eq!(selection_label(5, 3), "5 marked · 2 hidden");
        assert_eq!(selection_label(3, 0), "3 marked · 3 hidden");
    }

    #[test]
    fn enter_copies_only_on_a_fresh_exact_chord() {
        let mut picker = QuickSelect::new();
        picker.scan("./a.rs:3 ./a.rs:9");
        let args = Modifiers::CTRL | Modifiers::ALT;
        let locations = picker.copy_locations().unwrap();
        for (mods, expected) in [
            (Modifiers::NONE, "./a.rs:9"),
            (Modifiers::CTRL, "./a.rs:3\n./a.rs:9"),
            (Modifiers::SHIFT, r#"["./a.rs:3","./a.rs:9"]"#),
            (Modifiers::CTRL | Modifiers::SHIFT, "./a.rs"),
            (args, "'./a.rs'"),
            (args | Modifiers::SHIFT, locations.as_str()),
        ] {
            assert_eq!(
                enter_copy(&picker, 1, mods, false).as_deref(),
                Some(expected)
            );
            assert_eq!(enter_copy(&picker, 1, mods, true), None);
        }
        for other in [
            Modifiers::ALT,
            Modifiers::ALT | Modifiers::SHIFT,
            args | Modifiers::LOGO,
            args | Modifiers::SHIFT | Modifiers::LOGO,
        ] {
            assert_eq!(enter_copy(&picker, 1, other, false), None);
        }
    }

    #[test]
    fn plain_insert_is_distinct_from_paste_and_copy() {
        let insert = Key::Named(Named::Insert);
        assert!(matches!(
            mark_key(&insert, Modifiers::NONE, 2),
            Some(MarkAction::ToggleAt(2))
        ));
        for modifier in [Modifiers::CTRL, Modifiers::SHIFT, Modifiers::ALT] {
            assert!(mark_key(&insert, modifier, 2).is_none());
        }
        for key in ["m", "U", "r", "R"] {
            let key = Key::Character(key.into());
            assert!(mark_key(&key, Modifiers::CTRL, 0).is_some());
            assert!(mark_key(&key, Modifiers::NONE, 0).is_none());
            assert!(mark_key(&key, Modifiers::CTRL | Modifiers::SHIFT, 0).is_none());
        }
    }
}
