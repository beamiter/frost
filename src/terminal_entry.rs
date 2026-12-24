//! Welcome and workspace wallpapers. The history clip owns the welcome controls.
//! Live terminals keep all keyboard, pointer and IME handling above their scenes.
use crate::welcome_scene::{self, Shape, WelcomeTheme};
use crate::{glass_profile::FONT_SANS, keybindings::KeyBindings, Message};
use iced::advanced::image::Handle;
use iced::widget::canvas::{self, Canvas, Frame, Geometry, Path, Stroke};
use iced::widget::{button, checkbox, column, container, row, stack, text, Space};
use iced::{Alignment, Border, Color, Element, Font, Length, Point, Rectangle, Renderer, Theme};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::{Duration, Instant};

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
    ToggleWorkspaceWallpaper(bool),
    SetWelcomeTheme(WelcomeTheme),
}

impl std::fmt::Display for WelcomeTheme {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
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
}

// Cache a small, bilinearly filtered sprite for each color in the Aura palette.
// Its alpha and radius vary every frame; neither requires another texture upload.
fn aura_sprite([r, g, b]: [u8; 3]) -> Handle {
    const SIDE: usize = 128;
    let mut pixels = Vec::with_capacity(SIDE * SIDE * 4);
    let unit = |i: usize| (i as f32 + 0.5) * (2.0 / SIDE as f32) - 1.0;
    for y in 0..SIDE {
        let dy = unit(y);
        for x in 0..SIDE {
            let dx = unit(x);
            // Cubic falloff in squared distance has zero slope at both edges.
            let alpha = (1.0 - dx * dx - dy * dy).max(0.0).powi(3);
            pixels.extend_from_slice(&[r, g, b, (255.0 * alpha).round() as u8]);
        }
    }
    Handle::from_rgba(SIDE as u32, SIDE as u32, pixels)
}

// Small seasonal lights sit between other vector details in the scene.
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

fn paint_aura(frame: &mut Frame, sprites: &mut HashMap<[u8; 3], Handle>, shape: Shape) {
    match shape {
        Shape::Glow([x, y], radius, [r, g, b, a]) => {
            let texture = sprites
                .entry([r, g, b])
                .or_insert_with_key(|rgb| aura_sprite(*rgb));
            frame.draw_image(
                Rectangle {
                    x: x - radius,
                    y: y - radius,
                    width: radius * 2.0,
                    height: radius * 2.0,
                },
                canvas::Image::new(texture.clone()).opacity(f32::from(a) / 255.0),
            );
        }
        other => paint_shape(frame, other),
    }
}

impl canvas::Program<Message> for WelcomeCanvas {
    type State = RefCell<HashMap<[u8; 3], Handle>>;

    fn draw(
        &self,
        state: &Self::State,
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
        if self.theme == WelcomeTheme::Aura {
            let mut sprites = state.borrow_mut();
            welcome_scene::draw_aura(w, h, self.phase, |shape| {
                paint_aura(&mut frame, &mut sprites, shape)
            });
        } else {
            welcome_scene::draw(self.theme, w, h, self.phase, |shape| {
                paint_shape(&mut frame, shape)
            });
        }
        vec![frame.into_geometry()]
    }
}

/// One non-interactive scene per visible terminal. Use Iced's local drawing
/// clock so a snowflake never runs App::update, PTY sync or a layout rebuild.
struct WorkspaceCanvas {
    theme: WelcomeTheme,
    paper: [u8; 3],
    opacity: f32,
    phase: f32,
    animate: bool,
}

type WorkspaceKey = (WelcomeTheme, [u8; 3], f32, f32);

#[derive(Default)]
struct WorkspaceState {
    key: Cell<Option<WorkspaceKey>>,
    landscape: canvas::Cache,
    moving: canvas::Cache,
    sprites: RefCell<HashMap<[u8; 3], Handle>>,
    last_frame: Option<Instant>,
    elapsed: Cell<Duration>,
}

impl WorkspaceCanvas {
    // Tint the scene toward the terminal paper below the grid so every
    // foreground, selection and image retains its original color.
    fn tint(&self, mut shape: Shape) -> Shape {
        let color = match &mut shape {
            Shape::Circle(_, _, color)
            | Shape::Glow(_, _, color)
            | Shape::Line(_, _, color)
            | Shape::Triangle(_, color) => color,
        };
        let weight = if self.theme == WelcomeTheme::Aura {
            0.38
        } else {
            0.22
        };
        for (channel, base) in color.iter_mut().zip(self.paper) {
            let paper = f32::from(base);
            *channel = (paper + (f32::from(*channel) - paper) * weight).round() as u8;
        }
        color[3] = (f32::from(color[3]) * self.opacity).round() as u8;
        shape
    }
}

impl canvas::Program<Message> for WorkspaceCanvas {
    type State = WorkspaceState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        bounds: Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        let canvas::Event::Window(iced::window::Event::RedrawRequested(now)) = event else {
            return None;
        };
        if !self.animate || bounds.width < 2. || bounds.height < 2. {
            state.last_frame = None;
            return None;
        }
        const FRAME: Duration = Duration::from_millis(50);
        let last = state.last_frame.get_or_insert(*now);
        let delta = now.saturating_duration_since(*last);
        if delta >= FRAME {
            // Do not jump through hidden time when the compositor resumes.
            *state.elapsed.get_mut() += delta.min(Duration::from_millis(150));
            *last = *now;
            state.moving.clear();
        }
        Some(canvas::Action::request_redraw_at(*last + FRAME))
    }

    fn draw(
        &self,
        state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<Geometry> {
        let key = Some((self.theme, self.paper, self.opacity, self.phase));
        let previous = state.key.replace(key);
        if previous != key {
            if previous.is_some_and(|(theme, ..)| theme != self.theme) {
                state.elapsed.set(Duration::ZERO);
            }
            state.landscape.clear();
            state.moving.clear();
            state.sprites.borrow_mut().clear();
        }
        let (w, h) = (bounds.width, bounds.height);
        let mut layers = Vec::with_capacity(2);
        if self.theme != WelcomeTheme::Aura {
            layers.push(state.landscape.draw(renderer, bounds.size(), |frame| {
                welcome_scene::draw_background(self.theme, w, h, |shape| {
                    paint_shape(frame, self.tint(shape));
                });
            }));
        }
        layers.push(state.moving.draw(renderer, bounds.size(), |frame| {
            let seconds = self.phase + state.elapsed.get().as_secs_f32();
            if self.theme == WelcomeTheme::Aura {
                let mut sprites = state.sprites.borrow_mut();
                welcome_scene::draw_workspace(self.theme, w, h, seconds, |shape| {
                    paint_aura(frame, &mut sprites, self.tint(shape));
                });
            } else {
                welcome_scene::draw_workspace_foreground(self.theme, w, h, seconds, |shape| {
                    paint_shape(frame, self.tint(shape));
                });
            }
        }));
        layers
    }
}

pub(crate) fn workspace(
    theme: WelcomeTheme,
    paper: [u8; 3],
    opacity: f32,
    phase: f32,
    animate: bool,
) -> Element<'static, Message> {
    Canvas::new(WorkspaceCanvas {
        theme,
        paper,
        opacity,
        phase,
        animate,
    })
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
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
    workspace_wallpaper: bool,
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

    let breath = if theme == WelcomeTheme::Aura {
        welcome_scene::breath(seconds)
    } else {
        0.5 + 0.5 * (seconds * 0.85).sin()
    };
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

    let toggle = |enabled, label: &'static str, action: fn(bool) -> Action| {
        checkbox(enabled)
            .label(label)
            .size(15.0 * scale)
            .spacing(7.0 * scale)
            .text_size(12.0 * scale)
            .style(|theme, status| checkbox::Style {
                text_color: Some(MUTED),
                ..checkbox::primary(theme, status)
            })
            .on_toggle(move |checked| Message::TerminalEntry(id, action(checked)))
    };
    let startup_toggle = container(
        row![
            toggle(
                show_welcome_on_startup,
                "Show welcome on startup",
                Action::ToggleWelcomeOnStartup
            ),
            toggle(
                workspace_wallpaper,
                "Keep background",
                Action::ToggleWorkspaceWallpaper
            ),
        ]
        .spacing(18.0 * scale),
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
    fn workspace_uses_only_local_redraws_and_pauses_without_time_jumps() {
        use iced::widget::canvas::Program;
        use iced::{event, mouse, window};

        let mut scene = WorkspaceCanvas {
            theme: WelcomeTheme::Winter,
            paper: [12, 22, 36],
            opacity: 1.0,
            phase: START_PHASE,
            animate: true,
        };
        let mut state = WorkspaceState::default();
        let bounds = Rectangle::with_size(iced::Size::new(900., 500.));
        let cursor = mouse::Cursor::Unavailable;
        let start = Instant::now();
        let redraw = |ms| {
            canvas::Event::Window(window::Event::RedrawRequested(
                start + Duration::from_millis(ms),
            ))
        };
        let (message, deadline, status) = scene
            .update(&mut state, &redraw(0), bounds, cursor)
            .unwrap()
            .into_inner();
        assert!(message.is_none());
        assert_eq!(status, event::Status::Ignored);
        assert_eq!(
            deadline,
            window::RedrawRequest::At(start + Duration::from_millis(50))
        );
        let press = canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
        assert!(scene.update(&mut state, &press, bounds, cursor).is_none());
        scene.update(&mut state, &redraw(8), bounds, cursor);
        assert_eq!(state.elapsed.get(), Duration::ZERO);
        scene.update(&mut state, &redraw(60), bounds, cursor);
        let paused = state.elapsed.get();
        assert_eq!(paused, Duration::from_millis(60));
        scene.animate = false;
        assert!(scene
            .update(&mut state, &redraw(160), bounds, cursor)
            .is_none());
        scene.animate = true;
        scene.update(&mut state, &redraw(60_000), bounds, cursor);
        assert_eq!(state.elapsed.get(), paused);
    }

    #[test]
    fn workspace_supports_dark_and_light_paper_and_invalidates_on_theme_change() {
        use iced::widget::canvas::Program;
        let renderer = Renderer::Secondary(crate::test_renderer::software_renderer());
        let state = WorkspaceState::default();
        for paper in [[12, 22, 36], [245, 245, 245]] {
            for theme in WelcomeTheme::ALL {
                let scene = WorkspaceCanvas {
                    theme,
                    paper,
                    opacity: 0.8,
                    phase: START_PHASE,
                    animate: false,
                };
                let Shape::Circle(_, _, rgba) =
                    scene.tint(Shape::Circle([0., 0.], 1., [255, 0, 255, 255]))
                else {
                    unreachable!()
                };
                assert!(paper
                    .iter()
                    .zip(rgba)
                    .all(|(base, channel)| base.abs_diff(channel) < 100));
                assert_eq!(rgba[3], 204);
                let layers = scene.draw(
                    &state,
                    &renderer,
                    &Theme::Dark,
                    Rectangle::with_size(iced::Size::new(860., 410.)),
                    iced::mouse::Cursor::Unavailable,
                );
                let aura = theme == WelcomeTheme::Aura;
                assert_eq!(layers.len(), if aura { 1 } else { 2 });
                assert_eq!(state.sprites.borrow().is_empty(), !aura);
            }
        }
    }

    #[test]
    fn aura_reuses_soft_glows_across_the_pulse() {
        use iced::widget::canvas::Program;
        let renderer = Renderer::Secondary(crate::test_renderer::software_renderer());
        let state = Default::default();
        let render = |phase| {
            WelcomeCanvas {
                theme: WelcomeTheme::Aura,
                phase,
            }
            .draw(
                &state,
                &renderer,
                &Theme::Dark,
                Rectangle::with_size(iced::Size::new(900.0, 600.0)),
                iced::mouse::Cursor::Unavailable,
            );
        };
        render(0.0);
        let first = state.borrow().clone();
        assert!(!first.is_empty());
        render(3.2);
        assert_eq!(first, *state.borrow());
        for handle in first.values() {
            let Handle::Rgba { width, pixels, .. } = handle else {
                panic!("Aura glows should be cached RGBA textures");
            };
            let side = *width as usize;
            let alpha = |x: usize| pixels[4 * (side / 2 * side + x) + 3];
            assert_eq!(alpha(0), 0);
            assert_eq!(alpha(side / 2), 255);
            assert!((1..=side / 2).all(|x| {
                let prev = alpha(x - 1);
                let next = alpha(x);
                prev <= next && next - prev < 10
            }));
        }
    }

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
