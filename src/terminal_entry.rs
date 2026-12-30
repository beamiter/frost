//! Welcome and workspace wallpapers. The history clip owns the welcome controls.
//! Live terminals keep all keyboard, pointer and IME handling above their scenes.
use crate::welcome_scene::{self, Scene, Shape, WelcomeTheme};
use crate::{glass_profile::FONT_SANS, keybindings::KeyBindings, Message};
use iced::advanced::image::Handle;
use iced::widget::canvas::{self, Canvas, Frame, Geometry, Path, Stroke};
use iced::widget::{button, checkbox, column, container, mouse_area, row, stack, text, Space};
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
    BrowseThemes(Option<WelcomeTheme>),
}

impl std::fmt::Display for WelcomeTheme {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

pub(crate) const START_PHASE: f64 = 0.85;

const TEXT: Color = Color::from_rgb8(241, 245, 255);
const MUTED: Color = Color::from_rgb8(168, 185, 210);
const ACCENT: Color = Color::from_rgb8(168, 199, 250);
const VIOLET: Color = Color::from_rgb8(196, 181, 253);
const BORDER: Color = Color::from_rgb8(43, 60, 85);
const PANEL: Color = Color::from_rgb8(20, 31, 48);

// Reuse soft glows by color. Changing alpha and radius requires no upload.
// Each canvas retains at most 16 × 128 × 128 × 4 bytes of sprite data.
const MAX_SPRITES: usize = 16;
fn glow_sprite([r, g, b]: [u8; 3]) -> Handle {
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

fn paint_shape(
    frame: &mut Frame,
    sprites: &mut HashMap<[u8; 3], Handle>,
    theme: WelcomeTheme,
    shape: Shape,
) {
    let color = |[r, g, b, a]: [u8; 4]| Color::from_rgba8(r, g, b, f32::from(a) / 255.0);
    let point = |[x, y]: [f32; 2]| Point::new(x, y);
    match shape {
        Shape::Circle(center, radius, rgba) => {
            frame.fill(&Path::circle(point(center), radius), color(rgba));
        }
        // Blend the two sky lights toward the opposite upper corner to avoid
        // visible full-screen rings and overdraw.
        Shape::Glow([x, y], radius, rgba)
            if radius >= frame.height() && theme != WelcomeTheme::Aura =>
        {
            let side = (frame.center().x - x).signum();
            let end = Point::new(x + side * radius * 0.65, y - radius * 0.65);
            let gradient = canvas::gradient::Linear::new(Point::new(x, y), end)
                .add_stop(0.0, color(rgba).scale_alpha(0.85))
                .add_stop(0.5, color(rgba).scale_alpha(0.31))
                .add_stop(1.0, color(rgba).scale_alpha(0.0));
            frame.fill_rectangle(Point::ORIGIN, frame.size(), gradient);
        }
        Shape::Glow([x, y], radius, [r, g, b, a])
            if theme == WelcomeTheme::Aura || radius >= frame.height() * 0.09 =>
        {
            if sprites.len() >= MAX_SPRITES && !sprites.contains_key(&[r, g, b]) {
                return draw_orb(
                    frame,
                    Point::new(x, y),
                    radius,
                    Color::from_rgba8(r, g, b, f32::from(a) / 255.),
                );
            }
            let texture = sprites
                .entry([r, g, b])
                .or_insert_with_key(|rgb| glow_sprite(*rgb));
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
        Shape::Glow(center, radius, rgba) => draw_orb(frame, point(center), radius, color(rgba)),
        Shape::Quad([a, b, c, d], [top, bottom]) => {
            let quad = Path::new(|path| {
                path.move_to(point(a));
                for corner in [b, c, d] {
                    path.line_to(point(corner));
                }
                path.close();
            });
            let midpoint =
                |[x, y]: [f32; 2], [u, v]: [f32; 2]| Point::new((x + u) / 2., (y + v) / 2.);
            let start = midpoint(a, b);
            let end = midpoint(c, d);
            if top == bottom || start.distance(end) < 0.001 {
                frame.fill(&quad, color(top));
            } else {
                let gradient = canvas::gradient::Linear::new(start, end)
                    .add_stop(0., color(top))
                    .add_stop(1., color(bottom));
                frame.fill(&quad, gradient);
            }
        }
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

/// A welcome screen hands its current animation phase to the live terminal.
/// Both the clock and the pulse on the welcome card run on local redraws, with
/// no per-frame application messages, PTY work or layout passes.
#[derive(Clone, Debug, Default)]
pub(crate) struct WallpaperClock {
    welcome_millis: std::sync::Arc<std::sync::atomic::AtomicU32>,
    busy_until: Option<Instant>,
    typing_until: Option<Instant>,
}

impl WallpaperClock {
    const ACTIVITY: Duration = Duration::from_millis(320);

    pub(crate) fn busy(&mut self) {
        self.busy_until = Some(Instant::now() + Self::ACTIVITY);
    }

    pub(crate) fn typing(&mut self) {
        self.busy();
        self.typing_until = self.busy_until;
    }

    fn phase(&self) -> f64 {
        START_PHASE
            + self
                .welcome_millis
                .load(std::sync::atomic::Ordering::Relaxed) as f64
                / 1000.
    }

    pub(crate) fn playback(&self, active: bool, animate: bool) -> Playback {
        Playback {
            clock: self.clone(),
            active,
            animate: active && animate,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Playback {
    clock: WallpaperClock,
    active: bool,
    animate: bool,
}

struct Wallpaper {
    theme: WelcomeTheme,
    paper: Option<([u8; 3], f32)>,
    playback: Playback,
}

type SceneKey = (WelcomeTheme, u16, Option<([u8; 3], f32)>);

// On a slow surface replaying even the cached sky gradients and overlapping
// ridges can hold up the next key. Flatten the *static* layer once. Keep
// particles, the pointer, terminal cells and the welcome page live.
fn raster_landscape(size: iced::Size, paint: impl FnOnce(&mut Frame)) -> Option<Handle> {
    use iced_tiny_skia::core::Renderer as _;
    use iced_tiny_skia::graphics::{geometry::Renderer as _, Viewport};

    let (w, h) = (size.width.ceil() as u32, size.height.ceil() as u32);
    // Bound both scratch space and retained bytes per pane. Never scale up
    // a low-resolution rendition of an oversized scene.
    if w == 0 || h == 0 || w > 2048 || h > 2048 || w * h > 2_097_152 {
        return None;
    }
    let mut pixels = tiny_skia::Pixmap::new(w, h)?;
    let mut mask = tiny_skia::Mask::new(w, h)?;
    let bounds = Rectangle::with_size(iced::Size::new(w as f32, h as f32));
    let viewport = Viewport::with_physical_size(iced::Size::new(w, h), 1.0);
    let mut renderer =
        Renderer::Secondary(iced_tiny_skia::Renderer::new(Font::DEFAULT, 14.0.into()));
    renderer.reset(bounds);
    let mut frame = Frame::new(&renderer, size);
    paint(&mut frame);
    renderer.draw_geometry(frame.into_geometry());
    let Renderer::Secondary(mut software) = renderer else {
        return None;
    };
    software.draw(
        &mut pixels.as_mut(),
        &mut mask,
        &viewport,
        &[bounds],
        Color::TRANSPARENT,
    );
    // Iced's Tiny Skia backend targets a BGRA surface. Undo both the
    // channel swap and premultiplication for a straight RGBA image.
    let mut bytes = pixels.take();
    for pixel in bytes.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
        let a = u32::from(pixel[3]);
        if a != 0 && a != 255 {
            for c in &mut pixel[..3] {
                *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    Some(Handle::from_rgba(w, h, bytes))
}

#[derive(Default)]
struct WallpaperState {
    flattened: Cell<bool>,
    last_size: Cell<Option<iced::Size>>,
    key: Cell<Option<SceneKey>>,
    landscape: canvas::Cache,
    moving: canvas::Cache,
    sprites: RefCell<HashMap<[u8; 3], Handle>>,
    last_frame: Option<Instant>,
    requested_frame: Option<Instant>,
    software_hold_until: Option<Instant>,
    slow_until: Option<Instant>,
    elapsed: Cell<Duration>,
    pointer: Option<[f32; 2]>,
}

impl Wallpaper {
    // Tint geometry below the terminal grid. Never fade text, selections or
    // images, and preserve the separate alpha of both ends of a gradient.
    fn tint(&self, mut shape: Shape) -> Shape {
        let Some((paper, opacity)) = self.paper else {
            return shape;
        };
        let weight = if self.theme == WelcomeTheme::Aura {
            0.38
        } else {
            0.22
        };
        let tint = |color: &mut [u8; 4]| {
            for (channel, base) in color.iter_mut().zip(paper) {
                let base = f32::from(base);
                *channel = (base + (f32::from(*channel) - base) * weight).round() as u8;
            }
            color[3] = (f32::from(color[3]) * opacity).round() as u8;
        };
        match &mut shape {
            Shape::Circle(_, _, color)
            | Shape::Glow(_, _, color)
            | Shape::Line(_, _, color)
            | Shape::Triangle(_, color) => tint(color),
            Shape::Quad(_, colors) => colors.iter_mut().for_each(tint),
        }
        shape
    }
}

impl canvas::Program<Message> for Wallpaper {
    type State = WallpaperState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        let canvas::Event::Window(iced::window::Event::RedrawRequested(now)) = event else {
            return None;
        };
        let visible = self.playback.active && bounds.width >= 2. && bounds.height >= 2.;
        if !visible || !self.playback.animate {
            state.last_frame = None;
            state.requested_frame = None;
            state.slow_until = None;
            if state.pointer.take().is_some() {
                state.moving.clear();
            }
            // Clock changes remain visible even in reduced motion mode.
            return (visible && self.theme == WelcomeTheme::Daylight).then(|| {
                let since_epoch = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default();
                canvas::Action::request_redraw_at(
                    *now + Duration::from_secs(60 - since_epoch.as_secs() % 60),
                )
            });
        }
        // Keep the moving layer cached across a key and its echo, or a
        // software scroll. Output alone must never extend either hold.
        if self.paper.is_some() && self.theme != WelcomeTheme::Daylight {
            let hold = self
                .playback
                .clock
                .typing_until
                .max(state.software_hold_until);
            if let Some(until) = hold.filter(|until| now < until) {
                if cursor.land().position_in(bounds).is_none() && state.pointer.take().is_some() {
                    state.moving.clear();
                }
                state.last_frame = None;
                state.requested_frame = Some(until);
                return Some(canvas::Action::request_redraw_at(until));
            }
        }
        let last = state.last_frame.get_or_insert(*now);
        let delta = now.saturating_duration_since(*last);
        const IDLE: Duration = Duration::from_millis(33);
        const BUSY: Duration = Duration::from_millis(110);
        // A late compositor frame backs off for a second. Our own slower
        // schedule must not continually extend that cooldown.
        let late = state.requested_frame.is_some_and(|due| *now > due + IDLE);
        if late {
            state.slow_until = Some(*now + Duration::from_secs(1));
        }
        let interval = if [state.slow_until, self.playback.clock.busy_until]
            .into_iter()
            .flatten()
            .any(|until| *now < until)
        {
            BUSY
        } else {
            IDLE
        };
        // The terminal above this layer owns all clicks, scrolls and drags.
        // Iced marks its cursor as levitating during the lower layer update.
        let pointer = cursor.land().position_in(bounds).map(|p| [p.x, p.y]);
        if pointer.is_none() && state.pointer.take().is_some() {
            state.moving.clear();
        }
        if late || delta >= interval || delta.is_zero() {
            *state.elapsed.get_mut() += delta.min(Duration::from_millis(150));
            *last = *now;
            state.pointer = match (state.pointer, pointer) {
                (Some([x, y]), Some([u, v])) => {
                    let follow = 1. - (-delta.as_secs_f32() * 16.).exp();
                    Some([x + (u - x) * follow, y + (v - y) * follow])
                }
                _ => pointer,
            };
            state.moving.clear();
        }
        let due = *last + interval;
        state.requested_frame = Some(due);
        Some(canvas::Action::request_redraw_at(due))
    }

    fn draw(
        &self,
        state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<Geometry> {
        let working = self.paper.is_some();
        let mut scene = Scene::new(self.theme, START_PHASE, working, state.pointer);
        let key = Some((self.theme, scene.minute, self.paper));
        let previous = state.key.replace(key);
        if previous != key {
            if previous.is_some_and(|(theme, ..)| theme != self.theme) {
                state.elapsed.set(Duration::ZERO);
                state.flattened.set(false);
            }
            state.landscape.clear();
            state.moving.clear();
            state.sprites.borrow_mut().clear();
        }
        if working {
            scene.seconds = self.playback.clock.phase() + state.elapsed.get().as_secs_f64();
        } else {
            self.playback.clock.welcome_millis.store(
                state.elapsed.get().as_millis() as u32,
                std::sync::atomic::Ordering::Relaxed,
            );
            scene.seconds = self.playback.clock.phase();
        }
        let (w, h) = (bounds.width, bounds.height);
        let mut layers = Vec::with_capacity(2);
        let mut sprites = state.sprites.borrow_mut();
        let mut paint = |frame: &mut Frame, shape| {
            paint_shape(frame, &mut sprites, self.theme, self.tint(shape))
        };
        if self.theme != WelcomeTheme::Aura {
            // Latch for this theme and size to avoid alternating between
            // vector and raster after the faster path catches up.
            let stable_size = state.last_size.replace(Some(bounds.size())) == Some(bounds.size());
            // Tiny Skia replays intersecting gradients even for a single
            // damaged cell. A costly repaint can still meet the animation
            // deadline, especially while typing pauses the foreground.
            // Only pre-render the shared seasonal sky. Replaying simple
            // vector scenes can be cheaper than scaling a cached bitmap.
            let seasonal_sky = matches!(self.theme, WelcomeTheme::Winter | WelcomeTheme::Christmas)
                && matches!(renderer, Renderer::Secondary(_));
            let flatten = seasonal_sky || state.slow_until.is_some();
            // Avoid a new bitmap and texture upload at every resize step.
            if !stable_size {
                state.flattened.set(false);
            } else if working && flatten && !state.flattened.replace(true) {
                state.landscape.clear();
            }
            layers.push(state.landscape.draw(renderer, bounds.size(), |frame| {
                let mut draw =
                    |target: &mut Frame| scene.background(w, h, |shape| paint(target, shape));
                if working && state.flattened.get() {
                    if let Some(image) = raster_landscape(bounds.size(), &mut draw) {
                        frame.draw_image(
                            Rectangle::with_size(bounds.size()),
                            canvas::Image::new(image),
                        );
                        return;
                    }
                }
                draw(frame);
            }));
        }
        layers.push(state.moving.draw(renderer, bounds.size(), |frame| {
            scene.foreground(w, h, |shape| paint(frame, shape));
        }));
        layers
    }
}

// Only an upper stack layer gets a renderer clip. This keeps cached glow
// images inside a split pane or thumbnail on both rendering backends.
fn clipped_canvas(
    program: impl canvas::Program<Message> + 'static,
    width: Length,
    height: Length,
) -> Element<'static, Message> {
    stack![
        Space::new().width(width).height(height),
        Canvas::new(program)
            .width(Length::Fill)
            .height(Length::Fill)
    ]
    .clip(true)
    .into()
}

// Canvas normally submits all geometry to one layer. Both renderers batch
// images after triangles inside that layer, so a baked sky would cover the
// snow. Clip each ordered pass separately. This background owns no input.
mod workspace_canvas {
    use super::*;
    use iced::advanced::widget::{tree, Tree};
    use iced::advanced::{layout, mouse, renderer, Clipboard, Layout, Shell, Widget};
    use iced::widget::canvas::Program;
    use iced::{Event, Size, Vector};
    use iced_tiny_skia::core::Renderer as _;
    use iced_tiny_skia::graphics::geometry::Renderer as _;

    pub(super) struct Layers {
        pub(super) scene: Wallpaper,
        pub(super) last_interaction: Option<Instant>,
    }

    impl Widget<Message, Theme, Renderer> for Layers {
        fn tag(&self) -> tree::Tag {
            tree::Tag::of::<Self>()
        }

        fn state(&self) -> tree::State {
            tree::State::new(WallpaperState::default())
        }

        fn size(&self) -> Size<Length> {
            Size::new(Length::Fill, Length::Fill)
        }

        fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
            layout::atomic(limits, Length::Fill, Length::Fill)
        }

        fn update(
            &mut self,
            tree: &mut Tree,
            event: &Event,
            layout: Layout<'_>,
            cursor: mouse::Cursor,
            renderer: &Renderer,
            _: &mut dyn Clipboard,
            shell: &mut Shell<'_, Message>,
            _: &Rectangle,
        ) {
            let state: &mut WallpaperState = tree.state.downcast_mut();
            state.software_hold_until = self
                .last_interaction
                .filter(|_| matches!(renderer, Renderer::Secondary(_)))
                .map(|at| at + WallpaperClock::ACTIVITY);
            if let Some(action) = self.scene.update(state, event, layout.bounds(), cursor) {
                let (_, redraw, _) = action.into_inner();
                shell.request_redraw_at(redraw);
            }
        }

        fn draw(
            &self,
            tree: &Tree,
            renderer: &mut Renderer,
            theme: &Theme,
            _: &renderer::Style,
            layout: Layout<'_>,
            cursor: mouse::Cursor,
            viewport: &Rectangle,
        ) {
            let bounds = layout.bounds();
            let Some(clip) = bounds.intersection(viewport) else {
                return;
            };
            if bounds.width < 1. || bounds.height < 1. {
                return;
            }
            let offset = Vector::new(bounds.x, bounds.y);
            for geometry in
                self.scene
                    .draw(tree.state.downcast_ref(), renderer, theme, bounds, cursor)
            {
                renderer.with_layer(clip, |renderer| {
                    renderer.with_translation(offset, |renderer| renderer.draw_geometry(geometry));
                });
            }
        }
    }
}

pub(crate) fn workspace(
    theme: WelcomeTheme,
    paper: [u8; 3],
    opacity: f32,
    playback: Playback,
    last_scroll: Option<Instant>,
    last_plain_echo: Option<Instant>,
) -> Element<'static, Message> {
    Element::new(workspace_canvas::Layers {
        scene: Wallpaper {
            theme,
            paper: Some((paper, opacity)),
            playback,
        },
        last_interaction: last_scroll.max(last_plain_echo),
    })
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

fn caption(
    value: impl iced::widget::text::IntoFragment<'static>,
    size: f32,
    color: Color,
    bold: bool,
) -> text::Text<'static> {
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
        WelcomeTheme::Rain => Color::from_rgb8(164, 200, 255),
        WelcomeTheme::Aurora => Color::from_rgb8(133, 246, 209),
        WelcomeTheme::Sakura => Color::from_rgb8(255, 183, 212),
        WelcomeTheme::Ocean => Color::from_rgb8(112, 224, 255),
        WelcomeTheme::Meteors => Color::from_rgb8(207, 183, 255),
        WelcomeTheme::Daylight => Color::from_rgb8(255, 200, 136),
        WelcomeTheme::Dunes => Color::from_rgb8(255, 186, 134),
        WelcomeTheme::Fireflies => Color::from_rgb8(181, 246, 156),
        WelcomeTheme::Orbit => Color::from_rgb8(186, 196, 255),
    }
}

pub(crate) fn picker_key(
    key: &iced::keyboard::Key,
    modifiers: iced::keyboard::Modifiers,
    repeat: bool,
    current: WelcomeTheme,
    focus: Option<WelcomeTheme>,
) -> Option<Action> {
    use iced::keyboard::{key::Named, Key, Modifiers};
    if matches!(key, Key::Named(Named::F6)) && modifiers == (Modifiers::CTRL | Modifiers::SHIFT) {
        return Some(Action::BrowseThemes(if repeat {
            focus
        } else {
            focus.is_none().then_some(current)
        }));
    }
    let theme = focus?;
    if modifiers != Modifiers::NONE {
        return None;
    }
    match key {
        Key::Named(Named::Escape) => Some(Action::BrowseThemes(None)),
        Key::Named(Named::Enter) if !repeat => Some(Action::SetWelcomeTheme(theme)),
        Key::Named(Named::ArrowLeft) => Some(Action::BrowseThemes(Some(theme.offset(-1)))),
        Key::Named(Named::ArrowRight) => Some(Action::BrowseThemes(Some(theme.offset(1)))),
        Key::Named(Named::Home) => Some(Action::BrowseThemes(WelcomeTheme::ALL.first().copied())),
        Key::Named(Named::End) => Some(Action::BrowseThemes(WelcomeTheme::ALL.last().copied())),
        Key::Named(Named::ArrowUp) => Some(Action::BrowseThemes(Some(theme.offset(-4)))),
        Key::Named(Named::ArrowDown) => Some(Action::BrowseThemes(Some(theme.offset(4)))),
        _ => None,
    }
}

/// Static thumbnails use the same artwork at the same logical size as a
/// window. No additional animation clocks run when the chooser opens.
struct Thumbnail(WelcomeTheme);

impl canvas::Program<Message> for Thumbnail {
    type State = (Cell<Option<(WelcomeTheme, u16)>>, canvas::Cache);

    fn draw(
        &self,
        state: &Self::State,
        renderer: &Renderer,
        _: &Theme,
        bounds: Rectangle,
        _: iced::mouse::Cursor,
    ) -> Vec<Geometry> {
        let scene = Scene::new(self.0, START_PHASE, false, None);
        let key = Some((self.0, scene.minute));
        if state.0.replace(key) != key {
            state.1.clear();
        }
        vec![state.1.draw(renderer, bounds.size(), |frame| {
            let scale = bounds.height / 420.;
            let mut sprites = HashMap::new();
            scene.draw(bounds.width / scale, 420., |mut shape| {
                // Scale geometry directly. Canvas transforms leave stroke widths
                // in logical pixels on the software renderer.
                let shrink = |point: &mut [f32; 2]| {
                    point[0] *= scale;
                    point[1] *= scale;
                };
                match &mut shape {
                    Shape::Line(points, width, _) => {
                        points.iter_mut().for_each(shrink);
                        *width *= scale;
                    }
                    Shape::Circle(center, radius, _) | Shape::Glow(center, radius, _) => {
                        shrink(center);
                        *radius *= scale;
                    }
                    Shape::Triangle(points, _) => points.iter_mut().for_each(shrink),
                    Shape::Quad(points, _) => points.iter_mut().for_each(shrink),
                }
                paint_shape(frame, &mut sprites, self.0, shape);
            });
        })]
    }
}

fn theme_picker(
    id: usize,
    current: WelcomeTheme,
    open: bool,
    scale: f32,
) -> Element<'static, Message> {
    let accent = theme_accent(current);
    let control = |label, width: f32, action, selected| {
        button(
            container(caption(
                label,
                if selected { 12. } else { 17. } * scale,
                accent,
                true,
            ))
            .center_x(width * scale)
            .center_y(28. * scale),
        )
        .padding(0)
        .on_press(Message::TerminalEntry(id, action))
        .style(move |_, status| {
            let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                background: Some(
                    accent
                        .scale_alpha(if hover {
                            0.23
                        } else if selected {
                            0.12
                        } else {
                            0.
                        })
                        .into(),
                ),
                border: Border {
                    radius: (14. * scale).into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        })
    };
    let title = if open {
        "Close   ×".to_owned()
    } else {
        format!("{}   ▾", current.label())
    };
    let choices = row![
        control(
            "‹".to_owned(),
            40.,
            Action::SetWelcomeTheme(current.offset(-1)),
            false
        ),
        control(
            title,
            112.,
            Action::BrowseThemes((!open).then_some(current)),
            true
        ),
        control(
            "›".to_owned(),
            40.,
            Action::SetWelcomeTheme(current.offset(1)),
            false
        )
    ];
    container(choices)
        .padding(3.0 * scale)
        .style(move |_| {
            surface(
                Color::from_rgba8(12, 20, 36, 0.92),
                accent.scale_alpha(0.35),
                17.0 * scale,
            )
        })
        .into()
}

fn gallery(
    id: usize,
    current: WelcomeTheme,
    focus: WelcomeTheme,
    width: f32,
    height: f32,
    scale: f32,
) -> Element<'static, Message> {
    let w = ((width / scale - 88.) / 4.).clamp(68., 150.) * scale;
    let h = ((height / scale - 180.) / 3.).clamp(36., 90.) * scale;
    let mut grid = column![].spacing(7. * scale).align_x(Alignment::Center);
    for themes in WelcomeTheme::ALL.chunks(4) {
        let mut line = row![].spacing(8. * scale);
        for &theme in themes {
            let active = theme == current;
            let focused = theme == focus;
            let accent = theme_accent(theme);
            let preview = clipped_canvas(Thumbnail(theme), w.into(), h.into());
            let mut label = row![caption(
                theme.label(),
                12. * scale,
                if active || focused { accent } else { TEXT },
                true
            )]
            .spacing(6. * scale);
            if active {
                label = label.push(caption("✓", 12. * scale, accent, true));
            }
            let tile = button(
                column![preview, label]
                    .spacing(3. * scale)
                    .align_x(Alignment::Center),
            )
            .padding(4. * scale)
            .on_press(Message::TerminalEntry(id, Action::SetWelcomeTheme(theme)))
            .style(move |_, status| {
                let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
                button::Style {
                    background: Some(
                        if focused || hover {
                            accent.scale_alpha(0.17)
                        } else {
                            PANEL
                        }
                        .into(),
                    ),
                    border: Border {
                        color: accent.scale_alpha(if focused || hover {
                            0.85
                        } else if active {
                            0.54
                        } else {
                            0.17
                        }),
                        width: if focused { 1.6 } else { 1.0 } * scale,
                        radius: (7. * scale).into(),
                    },
                    ..Default::default()
                }
            });
            line = line.push(mouse_area(tile).on_enter(Message::TerminalEntry(
                id,
                Action::BrowseThemes(Some(theme)),
            )));
        }
        grid = grid.push(line);
    }
    container(grid)
        .padding(9. * scale)
        .style(move |_| {
            surface(
                Color::from_rgba8(10, 18, 32, 0.96),
                theme_accent(current).scale_alpha(0.35),
                15. * scale,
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
    playback: Playback,
    browse: Option<WelcomeTheme>,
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

    let pulse = move |seconds: f64| {
        if theme == WelcomeTheme::Aura {
            welcome_scene::breath(seconds.rem_euclid(6.4) as f32)
        } else {
            0.5 + 0.5 * (seconds * 0.85).sin() as f32
        }
    };
    let accent = theme_accent(theme);
    let symbol_clock = playback.clock.clone();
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
            color: accent.scale_alpha(0.48 + 0.24 * pulse(symbol_clock.phase())),
            width: 1.2,
            radius: (17.0 * scale).into(),
        },
        shadow: iced::Shadow {
            color: accent.scale_alpha(0.24 + 0.16 * pulse(symbol_clock.phase())),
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

    let card_clock = playback.clock.clone();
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
                color: accent.scale_alpha(0.24 + 0.12 * pulse(card_clock.phase())),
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

    let backdrop = clipped_canvas(
        Wallpaper {
            theme: browse.unwrap_or(theme),
            paper: None,
            playback,
        },
        Length::Fill,
        Length::Fill,
    );
    let mut bar = row![].align_y(Alignment::Center);
    let (body, bottom) = if let Some(focus) = browse {
        let hint = if width >= 650. * scale {
            "Preview     ↑ ↓ ← →     Enter Apply     Esc Cancel"
        } else {
            "Preview    ↑ ↓ ← →    Enter    Esc"
        };
        bar = bar.push(
            container(caption(hint, 12. * scale, TEXT, true))
                .padding([7. * scale, 12. * scale])
                .style(move |_| {
                    surface(
                        Color::from_rgba8(12, 20, 36, 0.88),
                        accent.scale_alpha(0.28),
                        17. * scale,
                    )
                }),
        );
        (gallery(id, theme, focus, width, height, scale), 0.)
    } else {
        // Reserve the lower edge for snowbanks and the walking deer.
        (card.into(), (76.0 * scale).min(height * 0.20))
    };
    let foreground = column![
        bar.push(Space::new().width(Length::Fill))
            .push(theme_picker(id, theme, browse.is_some(), scale))
            .padding([10.0 * scale, 14.0 * scale]),
        container(body)
            .center(Length::Fill)
            .padding(iced::Padding::default().bottom(bottom)),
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

        let mut scene = Wallpaper {
            theme: WelcomeTheme::Winter,
            paper: Some(([12, 22, 36], 1.0)),
            playback: WallpaperClock::default().playback(true, true),
        };
        let mut state = WallpaperState::default();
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
            window::RedrawRequest::At(start + Duration::from_millis(33))
        );
        let press = canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
        assert!(scene.update(&mut state, &press, bounds, cursor).is_none());
        scene.update(&mut state, &redraw(8), bounds, cursor);
        assert_eq!(state.elapsed.get(), Duration::ZERO);
        scene.update(&mut state, &redraw(60), bounds, cursor);
        let paused = state.elapsed.get();
        assert_eq!(paused, Duration::from_millis(60));
        scene.playback.animate = false;
        assert!(scene
            .update(&mut state, &redraw(160), bounds, cursor)
            .is_none());
        assert!(state.last_frame.is_none() && state.requested_frame.is_none());
        assert_eq!(state.elapsed.get(), paused);
        assert!(scene
            .update(&mut state, &redraw(50_000), bounds, cursor)
            .is_none());
        assert_eq!(state.elapsed.get(), paused);
        scene.playback.animate = true;
        scene.update(&mut state, &redraw(60_000), bounds, cursor);
        assert_eq!(state.elapsed.get(), paused);
        assert!(state.requested_frame.is_some());
    }

    #[test]
    fn software_workspace_caches_the_sky_without_waiting_for_a_late_frame() {
        use iced::widget::canvas::Program;

        let renderer = Renderer::Secondary(crate::test_renderer::software_renderer());
        let draw = |scene: &Wallpaper, state: &WallpaperState, width| {
            let bounds = Rectangle::with_size(iced::Size::new(width, 80.));
            let layers = scene.draw(
                state,
                &renderer,
                &Theme::Dark,
                bounds,
                iced::mouse::Cursor::Unavailable,
            );
            assert_eq!(layers.len(), 2, "keep moving particles separate");
            assert!(state.slow_until.is_none());
            state.flattened.get()
        };
        let mut scene = Wallpaper {
            theme: WelcomeTheme::Winter,
            paper: Some(([12, 22, 36], 1.0)),
            playback: WallpaperClock::default().playback(true, true),
        };
        let state = WallpaperState::default();
        assert!(!draw(&scene, &state, 120.));
        assert!(draw(&scene, &state, 120.));
        assert!(!draw(&scene, &state, 140.));
        assert!(!draw(&scene, &state, 160.));
        assert!(draw(&scene, &state, 160.));

        scene.paper = None;
        let welcome = WallpaperState::default();
        assert!(!draw(&scene, &welcome, 120.));
        assert!(!draw(&scene, &welcome, 120.));
    }

    #[test]
    fn changing_workspace_theme_drops_the_prepared_sky_but_keeps_late_frame_fallback() {
        use iced::widget::canvas::Program;

        let renderer = Renderer::Secondary(crate::test_renderer::software_renderer());
        let mut state = WallpaperState::default();
        let draw = |state: &WallpaperState, theme| {
            let scene = Wallpaper {
                theme,
                paper: Some(([12, 22, 36], 1.0)),
                playback: WallpaperClock::default().playback(true, true),
            };
            let _ = scene.draw(
                state,
                &renderer,
                &Theme::Dark,
                Rectangle::with_size(iced::Size::new(120., 80.)),
                iced::mouse::Cursor::Unavailable,
            );
            state.flattened.get()
        };
        assert!(!draw(&state, WelcomeTheme::Christmas));
        assert!(draw(&state, WelcomeTheme::Christmas));
        assert!(!draw(&state, WelcomeTheme::Daylight));
        assert!(!draw(&state, WelcomeTheme::Daylight));
        state.slow_until = Some(Instant::now() + Duration::from_secs(1));
        assert!(draw(&state, WelcomeTheme::Daylight));
    }

    #[test]
    fn flattened_workspace_keeps_vector_particles_above_the_sky_and_inside_the_pane() {
        use iced::advanced::{layout, renderer, widget::Tree, Layout};
        use iced::mouse::Cursor;
        use iced_tiny_skia::core::{renderer::Headless as _, Renderer as _};

        let wallpaper = workspace(
            WelcomeTheme::Winter,
            [12, 22, 36],
            1.0,
            WallpaperClock::default().playback(true, true),
            None,
            None,
        );
        let widget = wallpaper.as_widget();
        let mut tree = Tree::new(widget);
        let state = tree.state.downcast_mut::<WallpaperState>();
        let size = iced::Size::new(5., 3.);
        let node = layout::Node::new(size).move_to(Point::new(1., 1.));
        let viewport = Rectangle::with_size(iced::Size::new(5., 5.));
        let mut renderer = Renderer::Secondary(crate::test_renderer::software_renderer());
        renderer.reset(Rectangle::with_size(iced::Size::new(7., 5.)));

        // Keep the real winter raster, replacing only the moving snow with a fixed red marker.
        state
            .key
            .set(Some((WelcomeTheme::Winter, 0, Some(([12, 22, 36], 1.0)))));
        state.last_size.set(Some(size));
        state.slow_until = Some(Instant::now());
        let _ = state.moving.draw(&renderer, size, |frame| {
            frame.fill_rectangle(
                Point::new(1., 1.),
                iced::Size::new(3., 1.),
                Color::from_rgb8(255, 0, 0),
            );
        });

        widget.draw(
            &tree,
            &mut renderer,
            &Theme::Dark,
            &renderer::Style::default(),
            Layout::new(&node),
            Cursor::Unavailable,
            &viewport,
        );
        assert!(tree.state.downcast_ref::<WallpaperState>().flattened.get());
        let pixels = renderer.screenshot(iced::Size::new(7, 5), 1., Color::TRANSPARENT);
        let pixel = |x: usize, y: usize| &pixels[(7 * y + x) * 4..][..4];
        assert_eq!(pixel(3, 2), &[255, 0, 0, 255]);
        assert_eq!(pixel(1, 1)[3], 255, "opaque sky");
        assert_eq!(pixel(0, 2)[3], 0, "outside the pane");
        assert_eq!(pixel(5, 2)[3], 0, "outside the viewport");
    }

    #[test]
    fn winter_workspace_submits_an_opaque_native_size_software_raster() {
        use iced::advanced::{layout, renderer, widget::Tree, Layout};
        use iced::mouse::Cursor;
        use iced_tiny_skia::core::{renderer::Headless as _, Renderer as _};
        use iced_tiny_skia::graphics::Image;

        let wallpaper = workspace(
            WelcomeTheme::Winter,
            [12, 22, 36],
            1.0,
            WallpaperClock::default().playback(true, true),
            None,
            None,
        );
        let widget = wallpaper.as_widget();
        let tree = Tree::new(widget);
        let pane = Rectangle {
            x: 24.,
            y: 80.,
            width: 752.,
            height: 605.,
        };
        let node = layout::Node::new(pane.size()).move_to(pane.position());
        let viewport = Rectangle::with_size(iced::Size::new(1100., 760.));
        let mut renderer = Renderer::Secondary(crate::test_renderer::software_renderer());
        for _ in 0..2 {
            renderer.reset(viewport);
            widget.draw(
                &tree,
                &mut renderer,
                &Theme::Dark,
                &renderer::Style::default(),
                Layout::new(&node),
                Cursor::Unavailable,
                &viewport,
            );
        }
        assert!(tree.state.downcast_ref::<WallpaperState>().flattened.get());
        let Renderer::Secondary(software) = &mut renderer else {
            unreachable!()
        };
        let sky = software
            .layers()
            .iter()
            .flat_map(|layer| &layer.images)
            .find_map(|item| {
                let Image::Raster { image, bounds, .. } = item else {
                    return None;
                };
                (*bounds == pane).then_some(image)
            })
            .expect("flattened Winter sky at its translated pane bounds");
        assert_eq!(sky.opacity, 1.);
        assert_eq!(f32::from(sky.rotation), 0.);
        let Handle::Rgba {
            width,
            height,
            pixels,
            ..
        } = &sky.handle
        else {
            panic!("expected cached RGBA wallpaper");
        };
        assert_eq!((*width, *height), (752, 605));
        assert_eq!(pixels.len(), 752 * 605 * 4);
        assert!(pixels.chunks_exact(4).all(|pixel| pixel[3] == 255));

        // Check the physical edges as well as the submitted geometry: a
        // one-pixel shift leaves a transparent seam along the pane.
        let frame = renderer.screenshot(iced::Size::new(1100, 760), 1., Color::TRANSPARENT);
        let alpha = |x: usize, y: usize| frame[(y * 1100 + x) * 4 + 3];
        for y in 80..685 {
            assert_eq!((alpha(23, y), alpha(24, y)), (0, 255));
            assert_eq!((alpha(775, y), alpha(776, y)), (255, 0));
        }
        for x in 24..776 {
            assert_eq!((alpha(x, 79), alpha(x, 80)), (0, 255));
            assert_eq!((alpha(x, 684), alpha(x, 685)), (255, 0));
        }
    }

    #[test]
    fn cached_landscape_is_bounded_and_keeps_straight_alpha() {
        use iced::advanced::image::Handle;
        for size in [iced::Size::new(4096., 2048.), iced::Size::new(0., 15.)] {
            assert!(raster_landscape(size, |_| unreachable!()).is_none());
        }
        let handle = raster_landscape(iced::Size::new(5., 3.), |frame| {
            frame.fill_rectangle(
                Point::ORIGIN,
                frame.size(),
                Color::from_rgba8(255, 0, 0, 0.5),
            );
        });
        let Some(Handle::Rgba { pixels, .. }) = handle else {
            panic!("expected a cached landscape");
        };
        assert_eq!(pixels.len(), 5 * 3 * 4);
        assert!(pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| p[0] == 255 && p[1] == 0 && p[2] == 0 && (127..=128).contains(&p[3])));
    }

    #[test]
    fn wallpaper_slows_during_activity_and_recovers_from_late_frames() {
        use iced::widget::canvas::Program;
        use iced::{mouse, window};
        let mut scene = Wallpaper {
            theme: WelcomeTheme::Aurora,
            paper: None,
            playback: WallpaperClock::default().playback(true, true),
        };
        let mut state = WallpaperState::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        scene.playback.clock.busy_until = Some(at(220));
        let mut tick = |ms| {
            let event = canvas::Event::Window(window::Event::RedrawRequested(at(ms)));
            let bounds = Rectangle::with_size(iced::Size::new(800., 400.));
            let (message, due, status) = scene
                .update(&mut state, &event, bounds, mouse::Cursor::Unavailable)
                .unwrap()
                .into_inner();
            assert!(message.is_none());
            assert_eq!(status, iced::event::Status::Ignored);
            due
        };
        assert_eq!(tick(0), window::RedrawRequest::At(at(110)));
        assert_eq!(tick(8), window::RedrawRequest::At(at(110)));
        assert_eq!(tick(110), window::RedrawRequest::At(at(220)));
        assert_eq!(tick(220), window::RedrawRequest::At(at(253)));
        assert_eq!(tick(310), window::RedrawRequest::At(at(420)));
        for ms in (420..=1300).step_by(110) {
            assert_eq!(tick(ms), window::RedrawRequest::At(at(ms + 110)));
        }
        assert_eq!(tick(1410), window::RedrawRequest::At(at(1443)));
    }

    #[test]
    fn software_scroll_reuses_particles_then_resumes_without_a_time_jump() {
        let start = Instant::now();
        assert_software_hold(start, Some(start), None);
    }

    #[test]
    fn software_plain_echo_reuses_particles_until_the_latest_key_or_scroll() {
        let previous = Instant::now();
        let start = previous + Duration::from_millis(100);
        assert_software_hold(start, None, Some(start));
        assert_software_hold(start, Some(previous), Some(start));
        assert_software_hold(start, Some(start), Some(previous));
    }

    fn assert_software_hold(start: Instant, scroll: Option<Instant>, echo: Option<Instant>) {
        use iced::advanced::{layout, widget::Tree, Layout, Shell};
        use iced::{mouse, window};

        let at = |ms| start + Duration::from_millis(ms);
        let mut wallpaper = workspace(
            WelcomeTheme::Winter,
            [12, 22, 36],
            1.0,
            WallpaperClock::default().playback(true, true),
            scroll,
            echo,
        );
        let mut tree = Tree::new(wallpaper.as_widget());
        let size = iced::Size::new(120., 80.);
        let renderer = Renderer::Secondary(crate::test_renderer::software_renderer());
        let node = layout::Node::new(size);
        let mut tick = |tree: &mut Tree, ms| {
            let mut messages = Vec::new();
            let mut shell = Shell::new(&mut messages);
            wallpaper.as_widget_mut().update(
                tree,
                &iced::Event::Window(window::Event::RedrawRequested(at(ms))),
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &Rectangle::with_size(size),
            );
            shell.redraw_request()
        };
        let draws = Cell::new(0);
        let paint = |tree: &Tree| {
            let state = tree.state.downcast_ref::<WallpaperState>();
            let _ = state
                .moving
                .draw(&renderer, size, |_| draws.set(draws.get() + 1));
            state.elapsed.get()
        };
        paint(&tree);
        for ms in [0, 110, 319] {
            assert_eq!(tick(&mut tree, ms), window::RedrawRequest::At(at(320)));
            assert_eq!(paint(&tree), Duration::ZERO);
        }
        assert_eq!(draws.get(), 1);
        assert_eq!(tick(&mut tree, 320), window::RedrawRequest::At(at(353)));
        assert_eq!(paint(&tree), Duration::ZERO);
        assert_eq!(draws.get(), 2);
        tick(&mut tree, 353);
        assert_eq!(paint(&tree), Duration::from_millis(33));
    }

    #[test]
    fn typing_reuses_the_workspace_scene_but_output_still_animates() {
        use iced::widget::canvas::Program;
        use iced::{event, mouse, window};

        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut scene = Wallpaper {
            theme: WelcomeTheme::Winter,
            paper: Some(([12, 22, 36], 1.0)),
            playback: WallpaperClock::default().playback(true, true),
        };
        let mut state = WallpaperState::default();
        let tick = |scene: &Wallpaper, state: &mut WallpaperState, ms, due| {
            let event = canvas::Event::Window(window::Event::RedrawRequested(at(ms)));
            let bounds = Rectangle::with_size(iced::Size::new(800., 400.));
            let (message, redraw, status) = scene
                .update(state, &event, bounds, mouse::Cursor::Unavailable)
                .unwrap()
                .into_inner();
            assert!(message.is_none());
            assert_eq!(status, event::Status::Ignored);
            assert_eq!(redraw, window::RedrawRequest::At(at(due)));
        };
        tick(&scene, &mut state, 0, 33);
        tick(&scene, &mut state, 33, 66);
        let phase = state.elapsed.get();
        scene.playback.clock.typing_until = Some(at(360));
        state.pointer = Some([1., 2.]);
        tick(&scene, &mut state, 40, 360);
        assert!(state.pointer.is_none());
        scene.playback.clock.typing_until = Some(at(520));
        tick(&scene, &mut state, 200, 520);
        scene.playback.clock.busy_until = Some(at(680));
        tick(&scene, &mut state, 360, 520);
        tick(&scene, &mut state, 520, 630);
        assert_eq!(state.elapsed.get(), phase);
        assert!(state.slow_until.is_none());
        tick(&scene, &mut state, 630, 740);
        assert_eq!(state.elapsed.get(), phase + Duration::from_millis(110));
        tick(&scene, &mut state, 740, 773);

        scene.theme = WelcomeTheme::Daylight;
        scene.playback.clock.typing_until = Some(at(1100));
        tick(&scene, &mut state, 773, 806);

        let mut clock = WallpaperClock::default();
        clock.busy();
        assert!(clock.typing_until.is_none());
        clock.typing();
        let typing = clock.typing_until;
        assert!(typing.is_some());
        clock.busy();
        assert_eq!(typing, clock.typing_until);
    }

    #[test]
    fn cursor_is_pane_relative_and_hidden_or_static_scenes_do_not_track_it() {
        use iced::widget::canvas::Program;
        use iced::{mouse, window};
        let mut scene = Wallpaper {
            theme: WelcomeTheme::Daylight,
            paper: Some(([22; 3], 1.)),
            playback: WallpaperClock::default().playback(true, true),
        };
        let mut state = WallpaperState::default();
        let start = Instant::now();
        let redraw = |ms| {
            canvas::Event::Window(window::Event::RedrawRequested(
                start + Duration::from_millis(ms),
            ))
        };
        let bounds = Rectangle::new(Point::new(200., 120.), iced::Size::new(800., 400.));
        let cursor = mouse::Cursor::Levitating(Point::new(250., 200.));
        scene.update(&mut state, &redraw(0), bounds, cursor);
        assert_eq!(state.pointer, Some([50., 80.]));
        scene.update(
            &mut state,
            &redraw(1),
            bounds,
            mouse::Cursor::Available(Point::ORIGIN),
        );
        assert!(state.pointer.is_none());
        scene.update(&mut state, &redraw(33), bounds, cursor);
        assert!(state.pointer.is_some());
        scene.playback.animate = false;
        let (_, request, _) = scene
            .update(&mut state, &redraw(50), bounds, cursor)
            .unwrap()
            .into_inner();
        assert!(state.pointer.is_none());
        assert!(
            matches!(request, window::RedrawRequest::At(due) if due > start && due <= start + Duration::from_secs(61))
        );
        scene.playback.active = false;
        assert!(scene
            .update(&mut state, &redraw(500), bounds, cursor)
            .is_none());
    }

    #[test]
    fn gallery_shortcuts_are_scoped_and_browsing_does_not_save() {
        use iced::keyboard::{key::Named, Key, Modifiers};
        use WelcomeTheme::*;
        let key = |named, modifiers, focus| {
            picker_key(&Key::Named(named), modifiers, false, Winter, focus)
        };
        let shortcut = Modifiers::CTRL | Modifiers::SHIFT;
        assert_eq!(
            key(Named::F6, shortcut, None),
            Some(Action::BrowseThemes(Some(Winter)))
        );
        assert_eq!(key(Named::F6, Modifiers::NONE, None), None);
        assert_eq!(key(Named::ArrowDown, Modifiers::NONE, None), None);
        assert_eq!(key(Named::ArrowDown, Modifiers::CTRL, Some(Winter)), None);
        assert_eq!(
            key(Named::ArrowDown, Modifiers::NONE, Some(Winter)),
            Some(Action::BrowseThemes(Some(Sakura)))
        );
        assert_eq!(
            key(Named::ArrowLeft, Modifiers::NONE, Some(Aura)),
            Some(Action::BrowseThemes(Some(Orbit)))
        );
        assert_eq!(
            key(Named::Enter, Modifiers::NONE, Some(Ocean)),
            Some(Action::SetWelcomeTheme(Ocean))
        );
        assert_eq!(
            key(Named::Escape, Modifiers::NONE, Some(Ocean)),
            Some(Action::BrowseThemes(None))
        );
    }

    #[test]
    fn glow_palette_is_bounded_for_changing_colors() {
        let renderer = Renderer::Secondary(crate::test_renderer::software_renderer());
        let mut frame = Frame::new(&renderer, iced::Size::new(420., 260.));
        let mut sprites = HashMap::new();
        for r in 0..64u8 {
            paint_shape(
                &mut frame,
                &mut sprites,
                WelcomeTheme::Meteors,
                Shape::Glow([100., 100.], 45., [r, 12, 56, 255]),
            );
        }
        assert_eq!(sprites.len(), MAX_SPRITES);
    }

    #[test]
    fn workspace_supports_dark_and_light_paper_and_invalidates_on_theme_change() {
        use iced::widget::canvas::Program;
        let renderer = Renderer::Secondary(crate::test_renderer::software_renderer());
        let state = WallpaperState::default();
        for paper in [[12, 22, 36], [245, 245, 245]] {
            for theme in WelcomeTheme::ALL {
                let scene = Wallpaper {
                    theme,
                    paper: Some((paper, 0.8)),
                    playback: WallpaperClock::default().playback(true, false),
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
                assert!(state.sprites.borrow().len() <= MAX_SPRITES);
            }
        }
    }

    #[test]
    fn aura_reuses_soft_glows_across_the_pulse() {
        use iced::widget::canvas::Program;
        let renderer = Renderer::Secondary(crate::test_renderer::software_renderer());
        let state = WallpaperState::default();
        let render = |phase| {
            state.elapsed.set(Duration::from_secs_f32(phase));
            state.moving.clear();
            Wallpaper {
                theme: WelcomeTheme::Aura,
                paper: None,
                playback: WallpaperClock::default().playback(true, true),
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
        let first = state.sprites.borrow().clone();
        assert!(!first.is_empty());
        render(3.2);
        assert_eq!(first, *state.sprites.borrow());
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
            let click = |focus, x, y| {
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
                    WallpaperClock::default().playback(true, true),
                    focus,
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
                let cursor = mouse::Cursor::Available(Point::new(x, y));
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
                // Entering a thumbnail emits a transient preview before release applies it.
                let Some(Message::TerminalEntry(42, action)) = messages.last() else {
                    panic!("unexpected messages for gallery click at {x}, {y}");
                };
                *action
            };
            assert_eq!(
                click(None, width - 44. * scale, 25. * scale),
                Action::SetWelcomeTheme(WelcomeTheme::Christmas)
            );
            assert_eq!(
                click(None, width - 110. * scale, 25. * scale),
                Action::BrowseThemes(Some(WelcomeTheme::Winter))
            );
            let gallery = Some(WelcomeTheme::Winter);
            assert_eq!(
                click(
                    gallery,
                    width * 0.5 - 60. * scale,
                    height * 0.5 + 27. * scale
                ),
                Action::SetWelcomeTheme(WelcomeTheme::Sakura)
            );
            if width == 500. * scale {
                for (i, theme) in WelcomeTheme::ALL.into_iter().enumerate() {
                    let x = (71.5 + 119. * (i % 4) as f32) * scale;
                    let y = (94. + 74. * (i / 4) as f32) * scale;
                    assert_eq!(click(gallery, x, y), Action::SetWelcomeTheme(theme));
                }
            }
        }
    }
}
