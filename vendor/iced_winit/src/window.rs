mod state;

use state::State;

pub use crate::core::window::{Event, Id, RedrawRequest, Settings};

use crate::conversion;
use crate::core::alignment;
use crate::core::input_method;
use crate::core::mouse;
use crate::core::renderer;
use crate::core::text;
use crate::core::theme;
use crate::core::time::Instant;
use crate::core::{Color, InputMethod, Padding, Point, Rectangle, Size, Text};
use crate::graphics::Compositor;
use crate::program::{self, Program};
use crate::runtime::window::raw_window_handle;

use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::monitor::MonitorHandle;

use std::collections::BTreeMap;
use std::sync::Arc;

pub struct WindowManager<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    aliases: BTreeMap<winit::window::WindowId, Id>,
    entries: BTreeMap<Id, Window<P, C>>,
}

impl<P, C> WindowManager<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    pub fn new() -> Self {
        Self {
            aliases: BTreeMap::new(),
            entries: BTreeMap::new(),
        }
    }

    pub fn insert(
        &mut self,
        id: Id,
        window: Arc<winit::window::Window>,
        program: &program::Instance<P>,
        compositor: &mut C,
        exit_on_close_request: bool,
        system_theme: theme::Mode,
    ) -> &mut Window<P, C> {
        let state = State::new(program, id, &window, system_theme);
        let surface_size = state.physical_size();
        let surface_version = state.surface_version();
        let xwayland = supports_xwayland_output_tracking(&window);
        let (surface, fifo_proof) = observe_surface(xwayland, || {
            compositor.create_surface(window.clone(), surface_size.width, surface_size.height)
        });
        if log::log_enabled!(target: "iced_winit::redraw_control", log::Level::Debug) {
            let selected = compositor.information();
            log::debug!(target: "iced_winit::redraw_control", "selected renderer: backend={}, adapter={}", selected.backend, selected.adapter);
        }
        let renderer = compositor.create_renderer();
        let mut output_monitor = crate::redraw_control::OutputMonitor::new(xwayland);
        let mut terminal_output = None;
        output_monitor.configured(fifo_proof, || monitor_refresh_rate(&window), &mut terminal_output);

        let _ = self.aliases.insert(window.id(), id);

        crate::ime_control::register(id, &window);

        let _ = self.entries.insert(
            id,
            Window {
                raw: window,
                state,
                exit_on_close_request,
                surface: Some(surface),
                surface_version,
                surface_recovery: crate::surface_recovery::Recovery::default(),
                renderer,
                mouse_interaction: mouse::Interaction::None,
                redraw_at: None,
                pending_update: crate::redraw_control::PendingUpdate::default(),
                terminal_output,
                output_monitor,
                preedit: None,
                ime_state: None,
            },
        );

        self.entries
            .get_mut(&id)
            .expect("Get window that was just inserted")
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn is_idle(&self) -> bool {
        self.redraw_at().is_none()
    }

    pub fn redraw_at(&self) -> Option<Instant> {
        self.entries
            .values()
            .flat_map(|window| {
                [window.redraw_at, window.pending_update.deadline(),
                    window.terminal_output.as_ref().and_then(|output| output.deadline)]
                    .into_iter()
                    .flatten()
            })
            .min()
    }

    pub(crate) fn mark_terminal_change(&mut self) {
        for (_, window) in self.iter_mut() {
            if let Some(output) = window.terminal_output.as_mut() {
                output.mark_terminal_change();
            }
        }
    }

    pub fn first(&self) -> Option<&Window<P, C>> {
        self.entries.first_key_value().map(|(_id, window)| window)
    }

    pub fn iter_mut(
        &mut self,
    ) -> impl Iterator<Item = (Id, &mut Window<P, C>)> {
        self.entries.iter_mut().map(|(k, v)| (*k, v))
    }

    pub fn get(&self, id: Id) -> Option<&Window<P, C>> {
        self.entries.get(&id)
    }

    pub fn get_mut(&mut self, id: Id) -> Option<&mut Window<P, C>> {
        self.entries.get_mut(&id)
    }

    pub fn get_mut_alias(
        &mut self,
        id: winit::window::WindowId,
    ) -> Option<(Id, &mut Window<P, C>)> {
        let id = self.aliases.get(&id).copied()?;

        Some((id, self.get_mut(id)?))
    }

    pub fn last_monitor(&self) -> Option<MonitorHandle> {
        self.entries.values().last()?.raw.current_monitor()
    }

    pub fn remove(&mut self, id: Id) -> Option<Window<P, C>> {
        let window = self.entries.remove(&id)?;
        crate::ime_control::unregister(id);
        let _ = self.aliases.remove(&window.raw.id());

        Some(window)
    }
}

impl<P, C> Default for WindowManager<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    fn default() -> Self {
        Self::new()
    }
}

pub struct Window<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    pub raw: Arc<winit::window::Window>,
    pub state: State<P>,
    pub exit_on_close_request: bool,
    pub mouse_interaction: mouse::Interaction,
    // Taken and dropped before replacing a lost graphics device. Two live
    // swapchains must never compete for the same native window.
    pub surface: Option<C::Surface>,
    pub surface_version: u64,
    pub(crate) surface_recovery: crate::surface_recovery::Recovery,
    pub renderer: P::Renderer,
    pub redraw_at: Option<Instant>,
    pub(crate) pending_update: crate::redraw_control::PendingUpdate,
    pub(crate) terminal_output: Option<crate::redraw_control::TerminalOutput>,
    pub(crate) output_monitor: crate::redraw_control::OutputMonitor,
    preedit: Option<Preedit<P::Renderer>>,
    ime_state: Option<(Rectangle, input_method::Purpose)>,
}

fn supports_xwayland_output_tracking(window: &winit::window::Window) -> bool {
    #[cfg(all(target_os = "linux", feature = "x11"))]
    {
        use winit::platform::x11::WindowExtX11;
        window.is_xwayland() && window.supports_native_monitor_changes()
    }
    #[cfg(not(all(target_os = "linux", feature = "x11")))]
    {
        let _ = window;
        false
    }
}

fn monitor_refresh_rate(window: &winit::window::Window) -> Option<u32> {
    window.current_monitor().and_then(|monitor| monitor.refresh_rate_millihertz())
}

fn observe_surface<T>(xwayland: bool, configure: impl FnOnce() -> T) -> (T, bool) {
    #[cfg(target_os = "linux")]
    if xwayland {
        use wgpu_hal::vulkan::publication::{self, SurfaceOutputOrder};
        let (result, proof) = publication::observe_surface(configure);
        return (result, proof == Some(SurfaceOutputOrder::NvidiaHardwareFifo));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = xwayland;
    (configure(), false)
}

impl<P, C> Window<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    pub(crate) fn refresh_output_monitor(&mut self) -> bool {
        self.output_monitor.refresh(|| monitor_refresh_rate(&self.raw), &mut self.terminal_output)
    }

    pub(crate) fn reconfigure_surface(&mut self, compositor: &mut C, width: u32, height: u32) {
        let ((), proof) = observe_surface(self.output_monitor.is_xwayland(), || {
            compositor.configure_surface(self.surface.as_mut().expect("Configured surface"), width, height);
        });
        self.output_monitor.configured(proof, || monitor_refresh_rate(&self.raw), &mut self.terminal_output);
    }

    pub(crate) fn replace_surface(&mut self, compositor: &mut C, width: u32, height: u32) {
        let (surface, proof) = observe_surface(self.output_monitor.is_xwayland(), || {
            compositor.create_surface(self.raw.clone(), width, height)
        });
        self.surface = Some(surface);
        self.output_monitor.configured(proof, || monitor_refresh_rate(&self.raw), &mut self.terminal_output);
    }

    pub fn position(&self) -> Option<Point> {
        self.raw
            .outer_position()
            .ok()
            .map(|position| position.to_logical(self.raw.scale_factor()))
            .map(|position| Point {
                x: position.x,
                y: position.y,
            })
    }

    pub fn logical_size(&self) -> Size {
        self.state.logical_size()
    }

    pub fn request_redraw(&mut self, redraw_request: RedrawRequest) {
        match redraw_request {
            RedrawRequest::NextFrame => {
                self.raw.request_redraw();
                self.redraw_at = None;
            }
            RedrawRequest::At(at) => {
                self.redraw_at = Some(at);
            }
            RedrawRequest::Wait => {}
        }
    }

    pub fn request_input_method(&mut self, input_method: InputMethod) {
        match input_method {
            InputMethod::Disabled => {
                self.disable_ime();
            }
            InputMethod::Enabled {
                cursor,
                purpose,
                preedit,
            } => {
                let mut anchor = cursor;
                if let Some(preedit) = preedit {
                    if preedit.content.is_empty() {
                        self.preedit = None;
                    } else {
                        let mut overlay =
                            self.preedit.take().unwrap_or_else(Preedit::new);

                        anchor = overlay.update(
                            cursor,
                            self.state.logical_size(),
                            &preedit,
                            self.state.background_color(),
                            &self.renderer,
                        );

                        self.preedit = Some(overlay);
                    }
                } else {
                    self.preedit = None;
                }
                self.enable_ime(anchor, purpose);
            }
        }
    }

    pub fn update_mouse(&mut self, interaction: mouse::Interaction) {
        if interaction != self.mouse_interaction {
            if let Some(icon) = conversion::mouse_interaction(interaction) {
                self.raw.set_cursor(icon);

                if self.mouse_interaction == mouse::Interaction::Hidden {
                    self.raw.set_cursor_visible(true);
                }
            } else {
                self.raw.set_cursor_visible(false);
            }

            self.mouse_interaction = interaction;
        }
    }

    pub fn draw_preedit(&mut self) {
        if let Some(preedit) = &self.preedit {
            preedit.draw(
                &mut self.renderer,
                self.state.text_color(),
                self.state.background_color(),
                &Rectangle::new(
                    Point::ORIGIN,
                    self.state.viewport().logical_size(),
                ),
            );
        }
    }

    fn enable_ime(
        &mut self,
        cursor: Rectangle,
        purpose: input_method::Purpose,
    ) {
        if self.ime_state.is_none() {
            self.raw.set_ime_allowed(true);
        }

        // Iced's viewport combines application zoom and monitor scale.
        // Send physical units once, just like the inverse pointer mapping.
        let scale = self.state.scale_factor();
        let cursor = Rectangle {
            x: cursor.x * scale,
            y: cursor.y * scale,
            width: (cursor.width * scale).max(1.0),
            height: (cursor.height * scale).max(1.0),
        };
        if self.ime_state != Some((cursor, purpose)) {
            self.raw.set_ime_cursor_area(
                PhysicalPosition::new(cursor.x, cursor.y),
                PhysicalSize::new(cursor.width, cursor.height),
            );
            self.raw.set_ime_purpose(conversion::ime_purpose(purpose));

            self.ime_state = Some((cursor, purpose));
        }
    }

    fn disable_ime(&mut self) {
        if self.ime_state.is_some() {
            self.raw.set_ime_allowed(false);
            self.ime_state = None;
        }

        self.preedit = None;
    }
}

impl<P, C> raw_window_handle::HasWindowHandle for Window<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
{
    fn window_handle(
        &self,
    ) -> Result<
        raw_window_handle::WindowHandle<'_>,
        raw_window_handle::HandleError,
    > {
        self.raw.window_handle()
    }
}

impl<P, C> raw_window_handle::HasDisplayHandle for Window<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
{
    fn display_handle(
        &self,
    ) -> Result<
        raw_window_handle::DisplayHandle<'_>,
        raw_window_handle::HandleError,
    > {
        self.raw.display_handle()
    }
}

/// Return the overlay origin and OS candidate anchor in the same space.
/// A long composition scrolls just enough to keep its active span visible.
fn preedit_layout(
    cursor: Rectangle,
    viewport: Size,
    size: Size,
    offset: f32,
) -> (Point, Rectangle) {
    let right = (viewport.width - 1.0).max(0.0);
    let x = cursor.x.min(viewport.width - size.width).max(0.0)
        - (offset - right).max(0.0);
    let y = (cursor.y + cursor.height - size.height)
        .min(viewport.height - size.height)
        .max(0.0);
    let candidate = Rectangle {
        x: (x + offset).clamp(0.0, right),
        y,
        width: 1.0,
        height: size.height.min(viewport.height),
    };
    (Point::new(x, y), candidate)
}

/// A collapsed selection is drawn with a hair space. Some shapers skip
/// that glyph entirely, so its left edge may need the prefix advance.
fn preedit_caret_x(
    range: Option<std::ops::Range<usize>>,
    width: f32,
    span: impl Fn(usize) -> Option<Rectangle>,
) -> f32 {
    match range {
        Some(range) if range.is_empty() => {
            if range.start == 0 {
                return 0.0;
            }
            span(1)
                .map(|rect| rect.x)
                .or_else(|| span(0).map(|rect| rect.x + rect.width))
                .unwrap_or(width)
        }
        Some(_) => span(1).map_or(width, |rect| rect.x + rect.width),
        None => width,
    }
}

fn preedit_range(
    preedit: &input_method::Preedit,
) -> Option<std::ops::Range<usize>> {
    let range = preedit.selection.as_ref()?;
    let start = range.start.min(range.end);
    let end = range.start.max(range.end);
    preedit.content.get(start..end).map(|_| start..end)
}

struct Preedit<Renderer>
where
    Renderer: text::Renderer,
{
    position: Point,
    content: Renderer::Paragraph,
    spans: Vec<text::Span<'static, (), Renderer::Font>>,
}

impl<Renderer> Preedit<Renderer>
where
    Renderer: text::Renderer,
{
    fn new() -> Self {
        Self {
            position: Point::ORIGIN,
            spans: Vec::new(),
            content: Renderer::Paragraph::default(),
        }
    }

    fn update(
        &mut self,
        cursor: Rectangle,
        viewport: Size,
        preedit: &input_method::Preedit,
        background: Color,
        renderer: &Renderer,
    ) -> Rectangle {
        use text::Paragraph as _;

        let background = Color {
            a: 1.0,
            ..background
        };

        let selection = preedit_range(preedit);
        let spans = match &selection {
            Some(selection) => {
                vec![
                    text::Span::new(&preedit.content[..selection.start]),
                    text::Span::new(if selection.start == selection.end {
                        "\u{200A}"
                    } else {
                        &preedit.content[selection.start..selection.end]
                    })
                    .color(background),
                    text::Span::new(&preedit.content[selection.end..]),
                ]
            }
            _ => vec![text::Span::new(&preedit.content)],
        };

        let size = preedit.text_size.unwrap_or_else(|| renderer.default_size());
        if spans != self.spans.as_slice()
            || self.content.size() != size
            || self.content.font() != renderer.default_font()
        {
            self.content = Renderer::Paragraph::with_spans(Text {
                content: &spans,
                bounds: Size::INFINITE,
                size,
                line_height: text::LineHeight::default(),
                font: renderer.default_font(),
                align_x: text::Alignment::Default,
                align_y: alignment::Vertical::Top,
                shaping: text::Shaping::Advanced,
                wrapping: text::Wrapping::None,
            });

            self.spans.clear();
            self.spans
                .extend(spans.into_iter().map(text::Span::to_static));
        }

        let offset =
            preedit_caret_x(selection, self.content.min_width(), |index| {
                self.content.span_bounds(index).last().copied()
            });
        let (origin, candidate) =
            preedit_layout(cursor, viewport, self.content.min_bounds(), offset);
        self.position = origin;
        candidate
    }

    fn draw(
        &self,
        renderer: &mut Renderer,
        color: Color,
        background: Color,
        viewport: &Rectangle,
    ) {
        use text::Paragraph as _;

        if self.content.min_width() < 1.0 {
            return;
        }

        let bounds = Rectangle::new(self.position, self.content.min_bounds());
        let Some(clip) = bounds.intersection(viewport) else {
            return;
        };
        renderer.with_layer(clip, |renderer| {
            let background = Color {
                a: 1.0,
                ..background
            };

            renderer.fill_quad(
                renderer::Quad {
                    bounds,
                    ..Default::default()
                },
                background,
            );

            renderer.fill_paragraph(
                &self.content,
                bounds.position(),
                color,
                bounds,
            );

            const UNDERLINE: f32 = 2.0;

            renderer.fill_quad(
                renderer::Quad {
                    bounds: bounds.shrink(Padding {
                        top: bounds.height - UNDERLINE,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                color,
            );

            for span_bounds in self.content.span_bounds(1) {
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: span_bounds
                            + (bounds.position() - Point::ORIGIN),
                        ..Default::default()
                    },
                    color,
                );
            }
        });
    }
}

#[cfg(test)]
mod preedit_tests {
    use super::*;

    #[test]
    fn chinese_preedit_normalizes_reversed_and_ignores_invalid_bytes() {
        let mut preedit = input_method::Preedit {
            content: "你好a".into(),
            selection: Some(std::ops::Range { start: 6, end: 3 }),
            text_size: None,
        };
        assert_eq!(preedit_range(&preedit), Some(3..6));
        preedit.selection = Some(1..3);
        assert_eq!(preedit_range(&preedit), None);
        preedit.selection = Some(0..8);
        assert_eq!(preedit_range(&preedit), None);
    }

    #[test]
    fn collapsed_caret_uses_the_prefix_if_the_hair_space_has_no_glyph() {
        let prefix = Rectangle::with_size(Size::new(23.5, 21.));
        let spans = |index| (index == 0).then_some(prefix);
        assert_eq!(preedit_caret_x(Some(0..0), 48., spans), 0.0);
        assert_eq!(preedit_caret_x(Some(3..3), 48., spans), 23.5);
        assert_eq!(preedit_caret_x(None, 48., spans), 48.);
    }

    #[test]
    fn candidate_tracks_shaped_span_even_in_an_oversized_preedit() {
        let cursor =
            Rectangle::new(Point::new(72.25, 22.5), Size::new(8.25, 20.0));
        let viewport = Size::new(100.0, 44.0);
        for offset in [5.0, 25.5, 110.25] {
            let span =
                Rectangle::new(Point::new(offset, 0.0), Size::new(1.5, 21.0));
            let active = preedit_caret_x(Some(3..6), 120., |_| Some(span));
            let (origin, anchor) =
                preedit_layout(cursor, viewport, Size::new(120., 21.), active);
            assert_eq!(origin.x + offset + span.width, anchor.x);
            assert!(
                anchor.x >= 0.0 && anchor.x + anchor.width <= viewport.width
            );
            assert_eq!(anchor.y + anchor.height, cursor.y + cursor.height);
        }
    }
}
