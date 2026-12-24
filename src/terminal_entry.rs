//! Startup welcome overlay in the history clip. Keyboard and IME stay with the live shell.
//!
//! A single canvas and clock serve all backgrounds. Only the foreground contains controls.
use crate::welcome_scene::{self, Shape, WelcomeTheme};
use crate::{glass_profile::FONT_SANS, keybindings::KeyBindings, Message};
use iced::widget::canvas::{self, Canvas, Frame, Geometry, Path, Stroke};
use iced::widget::{button, checkbox, column, container, row, stack, text, Space};
use iced::{Alignment, Border, Color, Element, Font, Length, Point, Rectangle, Renderer, Theme};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Welcome,
    #[cfg(test)]
    Compact,
    Dismissed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Focus,
    Remote,
    New,
    ToggleWelcomeOnStartup(bool),
    SetWelcomeTheme(WelcomeTheme),
}

pub(crate) const START_PHASE: f32 = 0.85;

const TEXT: Color = Color::from_rgb8(241, 245, 255);
const MUTED: Color = Color::from_rgb8(168, 185, 210);
const ACCENT: Color = Color::from_rgb8(168, 199, 250);
const VIOLET: Color = Color::from_rgb8(196, 181, 253);
const BORDER: Color = Color::from_rgb8(43, 60, 85);
const PANEL: Color = Color::from_rgb8(20, 31, 48);

struct WelcomeCanvas {
    theme: WelcomeTheme,
    phase: f32,
    scale: f32,
}

// Iced canvas only supports linear gradients. Approximate the smaller radial
// glows and the original aura with concentric layers.
fn draw_orb(frame: &mut Frame, center: Point, radius: f32, color: Color) {
    const LAYERS: usize = 9;
    for i in (1..=LAYERS).rev() {
        let frac = i as f32 / LAYERS as f32;
        let weight = (1.0 - frac).powf(1.65) + 0.14 * (1.0 - frac);
        let a = (color.a * weight / (LAYERS as f32 * 0.34)).clamp(0.0, 0.38);
        if a > 0.002 {
            frame.fill(&Path::circle(center, radius * frac), Color { a, ..color });
        }
    }
}

fn paint_shape(frame: &mut Frame, shape: Shape) {
    let color = |[r, g, b, a]: [u8; 4]| Color::from_rgba8(r, g, b, f32::from(a) / 255.0);
    let point = |[x, y]: [f32; 2]| Point::new(x, y);
    match shape {
        Shape::Circle(center, radius, rgba) => {
            frame.fill(&Path::circle(point(center), radius), color(rgba));
        }
        // Blend the two sky lights toward the opposite upper corner to avoid
        // visible full-screen rings and overdraw.
        Shape::Glow([x, y], radius, rgba) if radius >= frame.height() => {
            let side = (frame.center().x - x).signum();
            let end = Point::new(x + side * radius * 0.65, y - radius * 0.65);
            let gradient = canvas::gradient::Linear::new(Point::new(x, y), end)
                .add_stop(0.0, color(rgba).scale_alpha(0.85))
                .add_stop(0.5, color(rgba).scale_alpha(0.31))
                .add_stop(1.0, color(rgba).scale_alpha(0.0));
            frame.fill_rectangle(Point::ORIGIN, frame.size(), gradient);
        }
        Shape::Glow(center, radius, rgba) => draw_orb(frame, point(center), radius, color(rgba)),
        Shape::Triangle([a, b, c], rgba) => {
            let triangle = Path::new(|path| {
                path.move_to(point(a));
                path.line_to(point(b));
                path.line_to(point(c));
                path.close();
            });
            frame.fill(&triangle, color(rgba));
        }
        Shape::Line([a, b], width, rgba) => frame.stroke(
            &Path::line(point(a), point(b)),
            Stroke::default()
                .with_color(color(rgba))
                .with_width(width)
                .with_line_cap(canvas::LineCap::Round),
        ),
    }
}

impl canvas::Program<Message> for WelcomeCanvas {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let w = bounds.width;
        let h = bounds.height;
        if w <= 1.0 || h <= 1.0 {
            return vec![frame.into_geometry()];
        }
        if self.theme != WelcomeTheme::Aura {
            welcome_scene::draw(self.theme, w, h, self.phase, |shape| {
                paint_shape(&mut frame, shape)
            });
            return vec![frame.into_geometry()];
        }
        let cx = w * 0.5;
        let cy = h * 0.48;
        let span = (w.min(h) / 540.0).clamp(0.58, 1.4) * self.scale;
        let p = self.phase;
        let breath = 0.5 + 0.5 * (p * 0.85).sin();

        // 1. Gemini Sapphire Blue orb
        let orb1_x = cx + (-106.0 * (p * 0.62).cos() - 26.0) * span;
        let orb1_y = cy + (-54.0 * (p * 0.48).sin() - 18.0) * span;
        let orb1_r = (212.0 + 36.0 * (p * 0.72).sin()) * span;
        draw_orb(
            &mut frame,
            Point::new(orb1_x, orb1_y),
            orb1_r,
            Color::from_rgba8(66, 133, 244, 0.24 + 0.10 * breath),
        );

        // 2. Nebula Violet / Amethyst orb
        let orb2_x = cx + (112.0 * (p * 0.53 + 1.8).cos() + 22.0) * span;
        let orb2_y = cy + (-38.0 * (p * 0.67 + 0.9).sin() - 8.0) * span;
        let orb2_r = (206.0 + 34.0 * (p * 0.64 + 1.5).sin()) * span;
        draw_orb(
            &mut frame,
            Point::new(orb2_x, orb2_y),
            orb2_r,
            Color::from_rgba8(155, 114, 203, 0.23 + 0.09 * (1.0 - breath)),
        );

        // 3. Warm Gemini Rose orb
        let orb3_x = cx + (72.0 * (p * 0.46 + 3.4).sin()) * span;
        let orb3_y = cy + (66.0 + 24.0 * (p * 0.74 + 2.2).cos()) * span;
        let orb3_r = (174.0 + 28.0 * (p * 0.81 + 2.6).sin()) * span;
        draw_orb(
            &mut frame,
            Point::new(orb3_x, orb3_y),
            orb3_r,
            Color::from_rgba8(217, 101, 112, 0.16 + 0.07 * breath),
        );

        // 4. Luminous Cyan central core bloom
        let core_r = (158.0 + 30.0 * breath) * span;
        draw_orb(
            &mut frame,
            Point::new(cx, cy - 22.0 * span),
            core_r,
            Color::from_rgba8(56, 189, 248, 0.15 + 0.09 * breath),
        );

        // 5. Sweeping iridescent Gemini breathing halo ring
        let ring_r = (212.0 + 12.0 * breath) * span;
        let segments = 64usize;
        let base_angle = p * 0.38;
        let palette = [
            (66.0_f32, 133.0, 244.0),
            (56.0, 189.0, 248.0),
            (155.0, 114.0, 203.0),
            (217.0, 101.0, 112.0),
        ];
        for i in 0..segments {
            let f0 = i as f32 / segments as f32;
            let f1 = (i + 1) as f32 / segments as f32;
            let a0 = base_angle + f0 * std::f32::consts::TAU;
            let a1 = base_angle + f1 * std::f32::consts::TAU;
            let p0 = Point::new(cx + a0.cos() * ring_r, cy + a0.sin() * ring_r);
            let p1 = Point::new(cx + a1.cos() * ring_r, cy + a1.sin() * ring_r);
            let t = f0 * palette.len() as f32;
            let idx = (t.floor() as usize) % palette.len();
            let next = (idx + 1) % palette.len();
            let frac = t - t.floor();
            let r = (palette[idx].0 * (1.0 - frac) + palette[next].0 * frac) as u8;
            let g = (palette[idx].1 * (1.0 - frac) + palette[next].1 * frac) as u8;
            let b = (palette[idx].2 * (1.0 - frac) + palette[next].2 * frac) as u8;
            let shimmer = 0.5 + 0.5 * (f0 * std::f32::consts::TAU * 2.0 + p * 1.1).sin();
            let alpha = (0.08 + 0.16 * shimmer) * (0.75 + 0.25 * breath);
            let seg = Path::line(p0, p1);
            frame.stroke(
                &seg,
                Stroke::default()
                    .with_width(1.6 * self.scale)
                    .with_color(Color::from_rgba8(r, g, b, alpha)),
            );
        }

        // 6. Delicate twinkling 4-point Gemini starlight sparkles
        let sparkles = [
            (
                -242.0_f32,
                -124.0_f32,
                6.0_f32,
                0.0_f32,
                (168u8, 199u8, 250u8),
            ),
            (246.0, -108.0, 6.8, 1.7, (196, 181, 253)),
            (-258.0, 88.0, 4.8, 3.1, (125, 211, 252)),
            (252.0, 96.0, 5.4, 4.5, (245, 184, 194)),
            (16.0, -182.0, 4.4, 2.3, (232, 240, 254)),
        ];
        for (dx, dy, size, offset, (r, g, b)) in sparkles {
            let twinkle = 0.5 + 0.5 * (p * 1.55 + offset).sin();
            let sx = cx + dx * span;
            let sy = cy + dy * span;
            let sr = size * span * (0.78 + 0.34 * twinkle);
            let inner = sr * 0.24;
            let alpha = 0.22 + 0.60 * twinkle;
            let star = Path::new(|builder| {
                builder.move_to(Point::new(sx, sy - sr));
                builder.line_to(Point::new(sx + inner, sy - inner));
                builder.line_to(Point::new(sx + sr, sy));
                builder.line_to(Point::new(sx + inner, sy + inner));
                builder.line_to(Point::new(sx, sy + sr));
                builder.line_to(Point::new(sx - inner, sy + inner));
                builder.line_to(Point::new(sx - sr, sy));
                builder.line_to(Point::new(sx - inner, sy - inner));
                builder.close();
            });
            frame.fill(&star, Color::from_rgba8(r, g, b, alpha));
        }

        vec![frame.into_geometry()]
    }
}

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

fn theme_accent(theme: WelcomeTheme) -> Color {
    match theme {
        WelcomeTheme::Aura => VIOLET,
        WelcomeTheme::Winter => Color::from_rgb8(175, 231, 255),
        WelcomeTheme::Christmas => Color::from_rgb8(255, 222, 156),
    }
}

fn theme_picker(id: usize, current: WelcomeTheme, scale: f32) -> Element<'static, Message> {
    let mut choices = row![].spacing(2.0 * scale);
    for theme in WelcomeTheme::ALL {
        let selected = theme == current;
        let accent = theme_accent(theme);
        let choice = button(caption(
            theme.label(),
            12.0 * scale,
            if selected { accent } else { MUTED },
            true,
        ))
        .padding([5.0 * scale, 12.0 * scale])
        .on_press(Message::TerminalEntry(id, Action::SetWelcomeTheme(theme)))
        .style(move |_, status| {
            let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                background: if selected {
                    Some(accent.scale_alpha(0.18).into())
                } else if hover {
                    Some(accent.scale_alpha(0.10).into())
                } else {
                    None
                },
                border: Border {
                    color: accent.scale_alpha(if selected { 0.5 } else { 0.0 }),
                    width: 1.0,
                    radius: (14.0 * scale).into(),
                },
                ..Default::default()
            }
        });
        choices = choices.push(choice);
    }
    container(choices)
        .padding(3.0 * scale)
        .style(move |_| {
            surface(
                Color::from_rgba8(12, 20, 36, 0.88),
                Color::from_rgba8(168, 199, 250, 0.27),
                17.0 * scale,
            )
        })
        .into()
}

pub(crate) fn expanded(width: f32, height: f32, phase: Phase, scale: f32) -> bool {
    phase == Phase::Welcome && width >= 500.0 * scale && height >= 300.0 * scale
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn view(
    id: usize,
    phase: Phase,
    width: f32,
    height: f32,
    scale: f32,
    keys: &KeyBindings,
    show_welcome_on_startup: bool,
    theme: WelcomeTheme,
    seconds: f32,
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

    let breath = 0.5 + 0.5 * (seconds * 0.85).sin();
    let accent = theme_accent(theme);
    let symbol = container(
        text(">_")
            .font(Font::MONOSPACE)
            .size(22.0 * scale)
            .color(accent),
    )
    .center(62.0 * scale)
    .style(move |_| container::Style {
        background: Some(
            iced::gradient::Linear::new(iced::Radians(2.4))
                .add_stop(0.0, Color::from_rgb8(37, 61, 104))
                .add_stop(0.6, Color::from_rgb8(40, 36, 82))
                .add_stop(1.0, Color::from_rgb8(25, 34, 56))
                .into(),
        ),
        border: Border {
            color: accent.scale_alpha(0.48 + 0.24 * breath),
            width: 1.2,
            radius: (17.0 * scale).into(),
        },
        shadow: iced::Shadow {
            color: Color::from_rgba8(66, 133, 244, 0.30 + 0.16 * breath),
            offset: iced::Vector::new(0.0, 8.0),
            blur_radius: 32.0,
        },
        ..Default::default()
    });

    let kicker = container(caption("✦  FROST TERMINAL", 10.0 * scale, accent, true))
        .padding([3.0 * scale, 11.0 * scale])
        .style(move |_| container::Style {
            background: Some(accent.scale_alpha(0.10).into()),
            border: Border {
                color: accent.scale_alpha(0.30),
                width: 1.0,
                radius: 999.0.into(),
            },
            ..Default::default()
        });

    let choice = |name, action| {
        let primary = matches!(action, Action::Focus);
        button(caption(
            name,
            13.0 * scale,
            if primary { TEXT } else { ACCENT },
            true,
        ))
        .padding([9.0 * scale, 16.0 * scale])
        .on_press(Message::TerminalEntry(id, action))
        .style(move |_, status| {
            let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
            let background: iced::Background = if primary && hover {
                iced::gradient::Linear::new(iced::Radians(2.3))
                    .add_stop(0.0, Color::from_rgba8(66, 133, 244, 0.58))
                    .add_stop(0.55, Color::from_rgba8(155, 114, 203, 0.50))
                    .add_stop(1.0, Color::from_rgba8(217, 101, 112, 0.34))
                    .into()
            } else if primary {
                iced::gradient::Linear::new(iced::Radians(2.3))
                    .add_stop(0.0, Color::from_rgba8(66, 133, 244, 0.42))
                    .add_stop(1.0, Color::from_rgba8(155, 114, 203, 0.36))
                    .into()
            } else if hover {
                Color::from_rgba8(54, 74, 108, 0.92).into()
            } else {
                Color::from_rgba8(36, 49, 73, 0.86).into()
            };
            button::Style {
                background: Some(background),
                border: Border {
                    color: if primary && hover {
                        Color::from_rgba8(196, 181, 253, 0.78)
                    } else if primary {
                        Color::from_rgba8(138, 180, 248, 0.62)
                    } else if hover {
                        Color::from_rgba8(138, 180, 248, 0.54)
                    } else {
                        Color::from_rgba8(138, 180, 248, 0.24)
                    },
                    width: 1.0,
                    radius: (11.0 * scale).into(),
                },
                shadow: if primary {
                    iced::Shadow {
                        color: Color::from_rgba8(66, 133, 244, if hover { 0.36 } else { 0.24 }),
                        offset: iced::Vector::new(0.0, 6.0),
                        blur_radius: 22.0,
                    }
                } else {
                    iced::Shadow::default()
                },
                ..Default::default()
            }
        })
    };
    // Yield decoration before controls when the history area is shallow.
    let short = height < 440.0 * scale;
    let gap = |h: f32| Space::new().height(h * scale * if short { 0.65 } else { 1.0 });
    let mut content = column![].align_x(Alignment::Center);
    if !short {
        content = content.push(symbol).push(gap(10.0));
    }
    if height >= 330.0 * scale {
        content = content.push(kicker).push(gap(8.0));
    }
    content = content
        .push(caption(
            "Start a terminal session",
            22.0 * scale,
            TEXT,
            true,
        ))
        .push(gap(6.0))
        .push(caption(
            "Type below to use the current shell, open a new one,\nor connect to an SSH host.",
            13.5 * scale,
            MUTED,
            false,
        ))
        .push(gap(18.0))
        .push(
            row![
                choice("Use this shell", Action::Focus),
                choice("Connect over SSH", Action::Remote),
                choice("New shell", Action::New),
            ]
            .spacing(10.0 * scale),
        );

    if width >= 620.0 * scale && height >= 510.0 * scale {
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
            .padding([scale, 6.0 * scale])
            .style(|_| {
                surface(
                    Color::from_rgba8(16, 26, 44, 0.85),
                    Color::from_rgba8(138, 180, 248, 0.26),
                    5.0,
                )
            });
            hints = hints.push(
                row![key, caption(name, 12.0 * scale, MUTED, false)]
                    .align_y(Alignment::Center)
                    .spacing(6.0 * scale),
            );
        }
        let rule = container(Space::new())
            .width(480.0 * scale)
            .height(1.0)
            .style(|_| {
                container::Style::default().background(Color::from_rgba8(138, 180, 248, 0.20))
            });
        content = content
            .push(gap(18.0))
            .push(rule)
            .push(gap(14.0))
            .push(hints);
    }

    let startup_toggle = container(
        checkbox(show_welcome_on_startup)
            .label("Show welcome page on startup")
            .size(15.0 * scale)
            .spacing(7.0 * scale)
            .text_size(12.0 * scale)
            .style(|theme, status| checkbox::Style {
                text_color: Some(MUTED),
                ..checkbox::primary(theme, status)
            })
            .on_toggle(move |checked| {
                Message::TerminalEntry(id, Action::ToggleWelcomeOnStartup(checked))
            }),
    )
    .padding([5.0 * scale, 13.0 * scale])
    .style(|_| container::Style {
        background: Some(Color::from_rgba8(17, 27, 45, 0.72).into()),
        border: Border {
            color: Color::from_rgba8(138, 180, 248, 0.24),
            width: 1.0,
            radius: 999.0.into(),
        },
        ..Default::default()
    });
    content = content.push(gap(16.0)).push(startup_toggle);

    let card = container(content)
        .padding([if short { 12.0 } else { 24.0 } * scale, 30.0 * scale])
        .style(move |_| container::Style {
            background: Some(
                iced::gradient::Linear::new(iced::Radians(2.4))
                    .add_stop(0.0, Color::from_rgba8(20, 31, 51, 0.88))
                    .add_stop(0.55, Color::from_rgba8(18, 24, 44, 0.91))
                    .add_stop(1.0, Color::from_rgba8(12, 18, 31, 0.94))
                    .into(),
            ),
            border: Border {
                color: accent.scale_alpha(0.24 + 0.12 * breath),
                width: 1.0,
                radius: (22.0 * scale).into(),
            },
            shadow: iced::Shadow {
                color: Color::from_rgba8(4, 9, 22, 0.48),
                offset: iced::Vector::new(0.0, 18.0),
                blur_radius: 48.0,
            },
            ..Default::default()
        });

    let backdrop = Canvas::new(WelcomeCanvas {
        theme,
        phase: seconds,
        scale,
    })
    .width(Length::Fill)
    .height(Length::Fill);

    // Reserve the lower edge of the canvas for snowbanks and the walking deer.
    let foreground = column![
        container(theme_picker(id, theme, scale))
            .align_right(Length::Fill)
            .padding([10.0 * scale, 14.0 * scale]),
        container(card)
            .center(Length::Fill)
            .padding(iced::Padding::default().bottom((76.0 * scale).min(height * 0.20))),
    ];
    Some(
        container(stack![backdrop, foreground])
            .width(Length::Fill)
            .height(Length::Fill)
            .clip(true)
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

    #[test]
    fn welcome_theme_click_only_selects_the_background_even_at_minimum_size() {
        use iced::advanced::{layout, widget::Tree, Layout, Shell};
        use iced::{mouse, Event, Size};

        let renderer = Renderer::Secondary(crate::test_renderer::software_renderer());
        for (width, height, scale) in [(500., 300., 1.), (1000., 600., 2.), (900., 620., 1.)] {
            let mut panel = view(
                42,
                Phase::Welcome,
                width,
                height,
                scale,
                &KeyBindings::default(),
                true,
                WelcomeTheme::Winter,
                START_PHASE,
            )
            .unwrap();
            let mut tree = Tree::new(panel.as_widget());
            let size = Size::new(width, height);
            let node = panel.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(size, size),
            );
            let mut messages = Vec::new();
            let cursor = mouse::Cursor::Available(Point::new(width - 44. * scale, 25. * scale));
            for event in [
                mouse::Event::ButtonPressed(mouse::Button::Left),
                mouse::Event::ButtonReleased(mouse::Button::Left),
            ] {
                panel.as_widget_mut().update(
                    &mut tree,
                    &Event::Mouse(event),
                    Layout::new(&node),
                    cursor,
                    &renderer,
                    &mut iced::advanced::clipboard::Null,
                    &mut Shell::new(&mut messages),
                    &Rectangle::with_size(size),
                );
            }
            assert!(matches!(
                &messages[..],
                [Message::TerminalEntry(
                    42,
                    Action::SetWelcomeTheme(WelcomeTheme::Christmas)
                )]
            ));
        }
    }
}
