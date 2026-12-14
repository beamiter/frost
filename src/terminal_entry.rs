//! The history clip owns these controls. Keyboard and IME stay with the live shell.
use crate::{glass_profile::FONT_SANS, keybindings::KeyBindings, Message};
use iced::widget::{button, column, container, row, text, Space};
use iced::{Alignment, Border, Color, Element, Font, Length};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Welcome,
    Compact,
    Dismissed,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Action {
    Focus,
    Remote,
    New,
}

const TEXT: Color = Color::from_rgb8(230, 237, 247);
const MUTED: Color = Color::from_rgb8(164, 181, 205);
const ACCENT: Color = Color::from_rgb8(133, 175, 255);
const BORDER: Color = Color::from_rgb8(43, 60, 85);
const OUTLINE: Color = Color::from_rgb8(87, 121, 176);
const PANEL: Color = Color::from_rgb8(20, 31, 48);

fn surface(background: Color, outline: Color, radius: f32) -> container::Style {
    container::Style {
        background: Some(background.into()),
        border: Border {
            color: outline,
            width: 1.0,
            radius: radius.into(),
        },
        ..Default::default()
    }
}

fn caption(value: &'static str, size: f32, color: Color, bold: bool) -> text::Text<'static> {
    text(value)
        .size(size)
        .color(color)
        .font(Font {
            weight: if bold {
                iced::font::Weight::Bold
            } else {
                iced::font::Weight::Normal
            },
            ..Font::with_name(FONT_SANS)
        })
        .align_x(Alignment::Center)
}

fn expanded(width: f32, height: f32, phase: Phase, scale: f32) -> bool {
    phase == Phase::Welcome && width >= 500.0 * scale && height >= 280.0 * scale
}

pub(crate) fn view(
    id: usize,
    phase: Phase,
    width: f32,
    height: f32,
    scale: f32,
    keys: &KeyBindings,
) -> Option<Element<'static, Message>> {
    if phase == Phase::Dismissed || width < 244.0 * scale || height < 68.0 * scale {
        return None;
    }
    if !expanded(width, height, phase, scale) {
        let mut hint = column![caption(
            "Run a command to get started",
            13.0 * scale,
            ACCENT,
            true
        )]
        .spacing(5)
        .align_x(Alignment::Center);
        if width >= 420.0 * scale && height >= 104.0 * scale {
            hint = hint.push(caption(
                "Select a finished command to reuse it. Right-click for actions.",
                12.0 * scale,
                MUTED,
                false,
            ));
        }
        let hint = container(hint)
            .padding([10, 18])
            .style(|_| surface(PANEL, BORDER, 9.0));
        return Some(
            container(hint)
                .center_x(Length::Fill)
                .padding(iced::Padding::default().top(20))
                .into(),
        );
    }

    let symbol = container(
        text(">_")
            .font(Font::MONOSPACE)
            .size(22.0 * scale)
            .color(ACCENT),
    )
    .center(56.0 * scale)
    .style(|_| container::Style {
        shadow: iced::Shadow {
            color: ACCENT.scale_alpha(0.16),
            offset: iced::Vector::new(0.0, 8.0),
            blur_radius: 28.0,
        },
        ..surface(Color::from_rgb8(30, 46, 70), OUTLINE, 15.0)
    });
    let choice = |name, action| {
        let primary = matches!(action, Action::Focus);
        button(caption(
            name,
            13.0 * scale,
            if primary { ACCENT } else { TEXT },
            true,
        ))
        .padding([8.0 * scale, 14.0 * scale])
        .on_press(Message::TerminalEntry(id, action))
        .style(move |_, status| {
            let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
            let fill = if hover {
                Color::from_rgb8(53, 76, 112)
            } else if primary {
                Color::from_rgb8(30, 48, 75)
            } else {
                Color::from_rgb8(44, 57, 78)
            };
            button::Style {
                background: Some(fill.into()),
                border: Border {
                    color: if primary || hover { OUTLINE } else { BORDER },
                    width: 1.0,
                    radius: 9.0.into(),
                },
                ..Default::default()
            }
        })
    };
    let gap = |height: f32| Space::new().height(height * scale);
    let mut content = column![
        symbol,
        gap(14.0),
        caption("Start a terminal session", 21.0 * scale, TEXT, true),
        gap(6.0),
        caption(
            "Type below to use the current shell, open a new one,\nor connect to an SSH host.",
            14.0 * scale,
            MUTED,
            false
        ),
        gap(18.0),
        row![
            choice("Use this shell", Action::Focus),
            choice("Connect over SSH", Action::Remote),
            choice("New shell", Action::New),
        ]
        .spacing(8.0 * scale),
    ]
    .align_x(Alignment::Center);

    if width >= 620.0 * scale {
        let mut hints = row![].spacing(18.0 * scale).align_y(Alignment::Center);
        for (key, name) in [
            (
                keys.chords_for("session:new").into_iter().next(),
                "New shell",
            ),
            (Some("Ctrl+Shift+P".into()), "Command palette"),
            (
                keys.chords_for("terminal:split_vertical")
                    .into_iter()
                    .next(),
                "Split pane",
            ),
        ] {
            let Some(key) = key.filter(|key| key.len() <= 14) else {
                continue;
            };
            let key = container(
                text(key)
                    .size(11.0 * scale)
                    .color(MUTED)
                    .font(Font::MONOSPACE),
            )
            .padding([1, 6])
            .style(|_| surface(PANEL, BORDER, 4.0));
            hints = hints.push(
                row![key, caption(name, 12.0 * scale, MUTED, false)]
                    .align_y(Alignment::Center)
                    .spacing(6),
            );
        }
        let rule = container(Space::new())
            .width(570.0 * scale)
            .height(1.0)
            .style(|_| container::Style::default().background(BORDER));
        content = content
            .push(gap(22.0))
            .push(rule)
            .push(gap(16.0))
            .push(hints);
    }
    Some(
        container(content)
            .center(Length::Fill)
            .clip(true)
            .style(|_| container::Style {
                background: Some(
                    iced::gradient::Linear::new(iced::Radians::PI)
                        .add_stop(0.0, Color::TRANSPARENT)
                        .add_stop(0.5, ACCENT.scale_alpha(0.055))
                        .add_stop(1.0, Color::TRANSPARENT)
                        .into(),
                ),
                ..Default::default()
            })
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn welcome_respects_pane_size_ui_zoom_and_explicit_collapse() {
        assert!(expanded(760.0, 420.0, Phase::Welcome, 1.0));
        assert!(!expanded(760.0, 420.0, Phase::Welcome, 2.0));
        assert!(!expanded(760.0, 420.0, Phase::Compact, 1.0));
        assert!(!expanded(760.0, 420.0, Phase::Dismissed, 1.0));
    }
}
